use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune_motion::NodeId;

use super::{FocusedPurity, PurityEvent, step_purity};
use crate::{
    Color, Cx, El, Env, Ime, Key, KeyEvent, RetainedRegion, Runtime, ScrollSpec, TextEdit,
    TextStyle, col, el, row, text, text_input,
};

const DT: f64 = 1.0 / 60.0;

fn editor_font() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn node_rect<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

fn node_text<S: 'static>(rt: &Runtime<S>, key: &str) -> String {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .text
        .unwrap_or_default()
}

fn scroll_offset<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    let core = rt.core();
    let id = core
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing scroll node {key:?}"))
        .id;
    core.scroll.scrolls.get(&id).map_or(0.0, |s| s.offset)
}

fn assert_layout_and_field_parity<S: 'static>(fast: &Runtime<S>, ref_rt: &Runtime<S>, label: &str) {
    let a_nodes = &fast.core().tree.nodes;
    let b_nodes = &ref_rt.core().tree.nodes;
    assert_eq!(a_nodes.len(), b_nodes.len(), "{label}: node count mismatch");
    for (i, (a, b)) in a_nodes.iter().zip(b_nodes.iter()).enumerate() {
        assert_eq!(a.path.as_str(), b.path.as_str(), "{label}: path at {i}");
        assert_eq!(
            [a.local.x.to_bits(), a.local.y.to_bits(), a.local.w.to_bits(), a.local.h.to_bits()],
            [b.local.x.to_bits(), b.local.y.to_bits(), b.local.w.to_bits(), b.local.h.to_bits()],
            "{label}: local rect mismatch at {i} ({:?})",
            a.path.as_str(),
        );
        assert_eq!(
            a.target.map(f32::to_bits),
            b.target.map(f32::to_bits),
            "{label}: target rect mismatch at {i} ({:?})",
            a.path.as_str(),
        );
    }
    assert_eq!(
        fast.core().focused_input().map(|i| i.edit.text.as_str()),
        ref_rt.core().focused_input().map(|i| i.edit.text.as_str()),
        "{label}: focused text mismatch",
    );
    assert_eq!(
        fast.core().focused_input().map(|i| (i.edit.anchor, i.edit.focus)),
        ref_rt.core().focused_input().map(|i| (i.edit.anchor, i.edit.focus)),
        "{label}: focused caret mismatch",
    );
    assert_eq!(
        fast.core().ime_area,
        ref_rt.core().ime_area,
        "{label}: ime_area mismatch",
    );
}

#[test]
fn purity_state_machine_transitions() {
    let mut state = FocusedPurity::default();
    assert_eq!(state, FocusedPurity::Unknown);

    let nid = NodeId(7);
    step_purity(
        &mut state,
        PurityEvent::ProbeFinished {
            region_id: None,
            node_id: nid,
            model_id: 42,
            pure: true,
        },
    );
    assert_eq!(
        state,
        FocusedPurity::Pure {
            node_id: nid,
            model_id: 42
        }
    );

    step_purity(&mut state, PurityEvent::Invalidated);
    assert_eq!(state, FocusedPurity::Unknown);

    step_purity(
        &mut state,
        PurityEvent::ProbeFinished {
            region_id: Some(9),
            node_id: nid,
            model_id: 42,
            pure: true,
        },
    );
    assert_eq!(
        state,
        FocusedPurity::RegionPure {
            region_id: 9,
            node_id: nid,
            model_id: 42
        }
    );

    step_purity(
        &mut state,
        PurityEvent::ProbeFinished {
            region_id: None,
            node_id: nid,
            model_id: 42,
            pure: false,
        },
    );
    assert_eq!(
        state,
        FocusedPurity::Impure {
            node_id: nid,
            model_id: 42
        }
    );
}

#[test]
fn focused_input_fast_path_skips_view_and_taffy_with_parity_and_caret_follow() {
    struct AppState {
        doc: TextEdit,
        views: Arc<AtomicUsize>,
    }

    fn view(s: &AppState, _: &mut Cx<AppState>) -> El {
        s.views.fetch_add(1, Ordering::Relaxed);
        let mut chrome = col().key("chrome").w(180.0).h_full();
        for i in 0..120 {
            chrome = chrome.child(
                el().key(format!("chrome-{i}"))
                    .size(160.0, 4.0)
                    .fill(Color::WHITE),
            );
        }
        let editor = col()
            .key("editor-scroll")
            .grow(1.0)
            .min_w(0.0)
            .h(120.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col().key("editor-pad").w_full().px(12.0).py(8.0).child(
                    text_input(&s.doc, editor_font())
                        .key("editor")
                        .w_full()
                        .color(Color::WHITE)
                        .on_edit(|a: &mut AppState| &mut a.doc)
                        .on_submit(|a: &mut AppState, _| a.doc.insert("\n")),
                ),
            );
        row().key("root").size(640.0, 480.0).child(chrome).child(editor)
    }

    let initial: String = (0..24)
        .map(|i| format!("Line {i:02}: steady prose inside a multi-paragraph editor."))
        .collect::<Vec<_>>()
        .join("\n");

    let make = || {
        let views = Arc::new(AtomicUsize::new(0));
        let mut doc = TextEdit::new(&initial);
        doc.focused = true;
        let len = doc.text.len();
        doc.set_caret(len);
        let mut rt = Runtime::new(
            AppState {
                doc,
                views: Arc::clone(&views),
            },
            view,
            (640.0, 480.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        (rt, views)
    };

    let (mut fast, views_fast) = make();
    let (mut ref_rt, _) = make();

    // First content edit runs the 1-time purity probe (`Rebuild`) and promotes to `FocusedPurity::Pure`.
    fast.key(KeyEvent::from(Key::Text("!".into())));
    fast.frame(DT);
    ref_rt.key(KeyEvent::from(Key::Text("!".into())));
    ref_rt.core_mut().commit.dirty = true;
    ref_rt.frame(DT);
    assert_layout_and_field_parity(&fast, &ref_rt, "after probe keystroke");
    assert!(
        scroll_offset(&fast, "editor-scroll") > 0.0,
        "caret_follow must scroll the multi-paragraph editor to the bottom caret",
    );

    // Subsequent typing & backspace inside the same wrapped line take the O(1) `focused_input` path:
    // 0 root `view()` calls, 0 Taffy solver visits, 0 placed nodes, pixel-identical layout & caret follow!
    let views_after_probe = views_fast.load(Ordering::Relaxed);
    let chrome0_epoch_before = fast
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("chrome-0"))
        .unwrap()
        .epoch;
    let editor_epoch_before = fast
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("editor"))
        .unwrap()
        .epoch;

    for ch in ["a", "b", "c"] {
        let commits_before = fast.stats.commits;
        fast.ime(Ime::Commit(ch.into()));
        fast.frame(DT);
        ref_rt.ime(Ime::Commit(ch.into()));
        ref_rt.core_mut().commit.dirty = true;
        ref_rt.frame(DT);

        assert_eq!(fast.stats.commits, commits_before + 1);
        assert_eq!(
            fast.stats.commits,
            fast.stats.rebuilds + fast.stats.relayouts + fast.stats.remounts,
            "frame stats invariant commits == rebuilds + relayouts + remounts",
        );
        assert_eq!(
            views_fast.load(Ordering::Relaxed),
            views_after_probe,
            "pure typing '{ch}' must skip root view()",
        );
        assert_eq!(
            fast.stats.layout_commit_kind,
            Some("focused_input"),
            "pure typing '{ch}' must take focused_input fast path",
        );
        assert_eq!(
            fast.stats.layout_solver_visits, 0,
            "same-height typing '{ch}' must skip Taffy compute_layout",
        );
        assert_eq!(fast.stats.layout_placed_nodes, 0);
        assert_eq!(fast.stats.layout_text_visited_nodes, 1);
        assert_layout_and_field_parity(&fast, &ref_rt, &format!("after typing {ch}"));
        assert!(
            (scroll_offset(&fast, "editor-scroll") - scroll_offset(&ref_rt, "editor-scroll")).abs()
                < 1e-3,
            "caret_follow scroll offset must stay identical on focused_input",
        );
    }

    // Surrounding chrome kept its exact PaintKeep epoch; only the focused editor bumped.
    let chrome0_epoch_after = fast
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("chrome-0"))
        .unwrap()
        .epoch;
    let editor_epoch_after = fast
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("editor"))
        .unwrap()
        .epoch;
    assert_eq!(chrome0_epoch_after, chrome0_epoch_before);
    assert_ne!(editor_epoch_after, editor_epoch_before);

    // Backspace & caret navigation also stay on `focused_input` with 0 view calls and 0 Taffy solves.
    fast.key(KeyEvent::from(Key::Backspace));
    fast.frame(DT);
    ref_rt.key(KeyEvent::from(Key::Backspace));
    ref_rt.core_mut().commit.dirty = true;
    ref_rt.frame(DT);
    assert_eq!(views_fast.load(Ordering::Relaxed), views_after_probe);
    assert_eq!(fast.stats.layout_commit_kind, Some("focused_input"));
    assert_eq!(fast.stats.layout_solver_visits, 0);
    assert_layout_and_field_parity(&fast, &ref_rt, "after backspace");

    fast.key(KeyEvent::from(Key::Left));
    fast.frame(DT);
    assert_eq!(views_fast.load(Ordering::Relaxed), views_after_probe);
    assert_eq!(fast.stats.layout_commit_kind, Some("focused_input"));
    assert_eq!(fast.stats.layout_solver_visits, 0);
}

#[test]
fn focused_input_fails_closed_on_empty_placeholder_transition() {
    struct State {
        edit: TextEdit,
        views: Arc<AtomicUsize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.fetch_add(1, Ordering::Relaxed);
        col().size(320.0, 120.0).child(
            text_input(&s.edit, editor_font())
                .key("field")
                .size(280.0, 60.0)
                .placeholder("Type here...", Color::WHITE.alpha(0.4))
                .on_edit(|a: &mut State| &mut a.edit),
        )
    }

    let views = Arc::new(AtomicUsize::new(0));
    let mut edit = TextEdit::new("");
    edit.focused = true;
    let mut rt = Runtime::new(
        State {
            edit,
            views: Arc::clone(&views),
        },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Empty -> non-empty flips placeholder visibility: must fail closed to Rebuild.
    let v0 = views.load(Ordering::Relaxed);
    rt.key(KeyEvent::from(Key::Text("a".into())));
    rt.frame(DT);
    assert_eq!(views.load(Ordering::Relaxed), v0 + 1);
    assert_ne!(rt.stats.layout_commit_kind, Some("focused_input"));

    // Probe non-empty -> non-empty ("a" -> "ab"), then fast path ("ab" -> "abc").
    rt.key(KeyEvent::from(Key::Text("b".into())));
    rt.frame(DT);
    let v_pure = views.load(Ordering::Relaxed);
    rt.key(KeyEvent::from(Key::Text("c".into())));
    rt.frame(DT);
    assert_eq!(views.load(Ordering::Relaxed), v_pure);
    assert_eq!(rt.stats.layout_commit_kind, Some("focused_input"));

    // Backspace back down to empty: "abc" -> "ab" -> "a" stay fast, "a" -> "" fails closed!
    rt.key(KeyEvent::from(Key::Backspace));
    rt.frame(DT);
    rt.key(KeyEvent::from(Key::Backspace));
    rt.frame(DT);
    assert_eq!(views.load(Ordering::Relaxed), v_pure);

    rt.key(KeyEvent::from(Key::Backspace));
    rt.frame(DT);
    assert_eq!(
        views.load(Ordering::Relaxed),
        v_pure + 1,
        "transition back to empty must fail closed to Rebuild for placeholder",
    );
    assert_eq!(rt.state.edit.text, "");
}

#[test]
fn focused_input_fails_closed_on_on_change_and_direct_sibling_reads() {
    // 1. `on_input_change` mutating sibling UI always fails closed and updates sibling.
    struct ChangeState {
        edit: TextEdit,
        edits: usize,
        views: Arc<AtomicUsize>,
    }

    fn change_view(s: &ChangeState, _: &mut Cx<ChangeState>) -> El {
        s.views.fetch_add(1, Ordering::Relaxed);
        col()
            .size(320.0, 120.0)
            .child(
                text_input(&s.edit, editor_font())
                    .key("field")
                    .size(280.0, 40.0)
                    .on_edit(|a: &mut ChangeState| &mut a.edit)
                    .on_input_change(|a: &mut ChangeState, _| a.edits += 1),
            )
            .child(text(format!("edits:{}", s.edits)).key("badge"))
    }

    let views = Arc::new(AtomicUsize::new(0));
    let mut edit = TextEdit::new("hi");
    edit.focused = true;
    edit.set_caret(2);
    let mut rt = Runtime::new(
        ChangeState {
            edit,
            edits: 0,
            views: Arc::clone(&views),
        },
        change_view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    for (k, ch) in ["!", "?", "."].into_iter().enumerate() {
        let v_before = views.load(Ordering::Relaxed);
        rt.key(KeyEvent::from(Key::Text(ch.into())));
        rt.frame(DT);
        assert_eq!(views.load(Ordering::Relaxed), v_before + 1);
        assert_eq!(node_text(&rt, "badge"), format!("edits:{}", k + 1));
    }

    // 2. Sibling reading `s.edit.text` directly (no `on_change`) is caught by purity probe.
    struct EchoState {
        edit: TextEdit,
    }
    fn echo_view(s: &EchoState, _: &mut Cx<EchoState>) -> El {
        col()
            .size(320.0, 120.0)
            .child(
                text_input(&s.edit, editor_font())
                    .key("field")
                    .size(280.0, 40.0)
                    .on_edit(|a: &mut EchoState| &mut a.edit),
            )
            .child(text(format!("echo:{}", s.edit.text)).key("echo"))
    }
    let mut echo_edit = TextEdit::new("ab");
    echo_edit.focused = true;
    echo_edit.set_caret(2);
    let mut rt_echo = Runtime::new(
        EchoState { edit: echo_edit },
        echo_view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_echo.frame(0.0);
    for (ch, want) in [("c", "echo:abc"), ("d", "echo:abcd"), ("e", "echo:abcde")] {
        rt_echo.key(KeyEvent::from(Key::Text(ch.into())));
        rt_echo.frame(DT);
        assert_eq!(node_text(&rt_echo, "echo"), want);
    }
}

#[test]
fn focused_input_fails_closed_on_auto_sizing_height_growth_and_secure_fields() {
    struct GrowState {
        edit: TextEdit,
        views: Arc<AtomicUsize>,
    }

    fn grow_view(s: &GrowState, _: &mut Cx<GrowState>) -> El {
        s.views.fetch_add(1, Ordering::Relaxed);
        col()
            .key("root")
            .size(300.0, 240.0)
            .child(
                text_input(&s.edit, editor_font())
                    .key("editor")
                    .w(240.0)
                    .return_inserts_newline(true)
                    .on_edit(|a: &mut GrowState| &mut a.edit),
            )
            .child(el().key("below").size(240.0, 24.0).fill(Color::WHITE))
    }

    let views = Arc::new(AtomicUsize::new(0));
    let mut edit = TextEdit::new("line 1");
    edit.focused = true;
    edit.set_caret(6);
    let mut rt = Runtime::new(
        GrowState {
            edit,
            views: Arc::clone(&views),
        },
        grow_view,
        (300.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Probe ("line 1" -> "line 1a"), then same-line fast commit ("line 1a" -> "line 1ab").
    rt.key(KeyEvent::from(Key::Text("a".into())));
    rt.frame(DT);
    let v_pure = views.load(Ordering::Relaxed);
    let below_y0 = node_rect(&rt, "below")[1];

    rt.key(KeyEvent::from(Key::Text("b".into())));
    rt.frame(DT);
    assert_eq!(views.load(Ordering::Relaxed), v_pure);
    assert_eq!(rt.stats.layout_commit_kind, Some("focused_input"));
    assert_eq!(rt.stats.layout_solver_visits, 0);
    assert_eq!(node_rect(&rt, "below")[1], below_y0);

    // Pressing Enter grows auto-sizing editor height: must fail closed and shift sibling `below`.
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(DT);
    assert_eq!(views.load(Ordering::Relaxed), v_pure + 1);
    assert_ne!(rt.stats.layout_commit_kind, Some("focused_input"));
    let below_y1 = node_rect(&rt, "below")[1];
    assert!(
        below_y1 > below_y0 + 10.0,
        "sibling below auto-sizing editor must shift down on newline ({below_y0} -> {below_y1})",
    );

    // Secure fields must never take the focused_input fast path.
    struct SecState {
        secret: TextEdit,
        views: Arc<AtomicUsize>,
    }
    fn sec_view(s: &SecState, _: &mut Cx<SecState>) -> El {
        s.views.fetch_add(1, Ordering::Relaxed);
        col().size(280.0, 80.0).child(
            text_input(&s.secret, editor_font())
                .key("pw")
                .single_line()
                .size(240.0, 30.0)
                .on_edit(|a: &mut SecState| &mut a.secret),
        )
    }
    let sec_views = Arc::new(AtomicUsize::new(0));
    let mut secret = TextEdit::new("ab").secure();
    secret.focused = true;
    secret.set_caret(2);
    let mut rt_sec = Runtime::new(
        SecState {
            secret,
            views: Arc::clone(&sec_views),
        },
        sec_view,
        (280.0, 80.0),
        Env::new(true, 1.0),
    );
    rt_sec.frame(0.0);
    for ch in ["c", "d", "e"] {
        let vb = sec_views.load(Ordering::Relaxed);
        rt_sec.key(KeyEvent::from(Key::Text(ch.into())));
        rt_sec.frame(DT);
        assert_eq!(sec_views.load(Ordering::Relaxed), vb + 1);
        assert_ne!(rt_sec.stats.layout_commit_kind, Some("focused_input"));
    }
}

#[test]
fn retained_region_editor_splices_across_on_change_and_ime_preedit() {
    struct RegState {
        edit: TextEdit,
        region: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &RegState, _: &mut Cx<RegState>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let composer = s
            .region
            .view("composer-region", |s: &RegState, _| {
                col().key("composer-box").w_full().h_full().children([
                    text_input(&s.edit, editor_font())
                        .key("composer")
                        .size(280.0, 32.0)
                        .on_edit(|a: &mut RegState| &mut a.edit)
                        .on_input_change(|a: &mut RegState, _| {
                            a.region.invalidate();
                        }),
                    text(format!("chars:{}", s.edit.text.len())).key("counter"),
                ])
            })
            .size(300.0, 60.0);
        let mut root = col().key("root").size(360.0, 220.0).child(composer);
        for i in 0..32 {
            root = root.child(
                el().key(format!("row-{i}"))
                    .size(300.0, 4.0)
                    .fill(Color::WHITE),
            );
        }
        root
    }

    let make = || {
        let views = Arc::new(AtomicUsize::new(0));
        let mut edit = TextEdit::new("hi");
        edit.focused = true;
        edit.set_caret(2);
        let mut rt = Runtime::new(
            RegState {
                edit,
                region: RetainedRegion::new(),
                root_views: Arc::clone(&views),
            },
            view,
            (360.0, 220.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        (rt, views)
    };

    let (mut rt_iso, views_iso) = make();
    let (mut rt_full, _) = make();

    // First keystroke probes exterior purity across `on_input_change` -> promotes to `RegionPure`.
    rt_iso.key(KeyEvent::from(Key::Text("!".into())));
    rt_iso.frame(DT);
    rt_full.key(KeyEvent::from(Key::Text("!".into())));
    rt_full.core_mut().commit.dirty = true;
    rt_full.frame(DT);
    let base_views = views_iso.load(Ordering::Relaxed);

    // Subsequent keystroke with `on_input_change` calling `s.region.invalidate()` splices via `Retained`.
    rt_iso.key(KeyEvent::from(Key::Text("?".into())));
    rt_iso.frame(DT);
    rt_full.key(KeyEvent::from(Key::Text("?".into())));
    rt_full.core_mut().commit.dirty = true;
    rt_full.frame(DT);
    assert_eq!(
        views_iso.load(Ordering::Relaxed),
        base_views,
        "focused typing in RetainedRegion with on_input_change must skip root view()",
    );
    assert_eq!(rt_iso.retained_stats().splices, 1);
    assert_eq!(node_text(&rt_iso, "counter"), "chars:4");
    assert_layout_and_field_parity(&rt_iso, &rt_full, "retained region on_change splice");

    // Active IME preedit (`Ime::Preedit` -> `Ime::Commit`) splices cleanly without root `Rebuild`!
    rt_iso.update_retained(|s, tx| {
        let _ = s.edit.ime(&Ime::Preedit("にほ".into(), Some((0, 6)), Vec::new()));
        tx.instant();
        s.region.invalidate();
    });
    rt_full.update(|s, tx| {
        let _ = s.edit.ime(&Ime::Preedit("にほ".into(), Some((0, 6)), Vec::new()));
        tx.instant();
    });
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert_eq!(
        views_iso.load(Ordering::Relaxed),
        base_views,
        "IME preedit inside RetainedRegion must splice without root Rebuild",
    );
    assert_eq!(rt_iso.retained_stats().splices, 2);
    assert!(rt_iso.core().focused_input().is_some_and(|i| i.edit.is_composing()));
    assert_layout_and_field_parity(&rt_iso, &rt_full, "retained region IME preedit splice");

    rt_iso.ime(Ime::Commit("日本".into()));
    rt_iso.frame(DT);
    rt_full.ime(Ime::Commit("日本".into()));
    rt_full.core_mut().commit.dirty = true;
    rt_full.frame(DT);
    assert_eq!(
        views_iso.load(Ordering::Relaxed),
        base_views,
        "IME commit inside RetainedRegion must stay on CommitKind::Retained",
    );
    assert_eq!(rt_iso.retained_stats().splices, 3);
    assert_layout_and_field_parity(&rt_iso, &rt_full, "retained region IME commit splice");
}