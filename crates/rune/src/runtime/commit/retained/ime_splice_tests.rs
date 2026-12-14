use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::{
    Clause, Color, Cx, El, Env, Ime, Key, KeyEvent, RetainedFallbackReason, RetainedRegion,
    Runtime, TextEdit, TextStyle, col, el, row, text, text_input,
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

fn assert_retained_input_parity<S: 'static>(
    rt_iso: &Runtime<S>,
    rt_full: &Runtime<S>,
    label: &str,
) {
    let iso_nodes = &rt_iso.core().tree.nodes;
    let full_nodes = &rt_full.core().tree.nodes;
    assert_eq!(iso_nodes.len(), full_nodes.len(), "{label}: node count mismatch");
    for (i, (a, b)) in iso_nodes.iter().zip(full_nodes.iter()).enumerate() {
        assert_eq!(a.path.as_str(), b.path.as_str(), "{label}: path at {i}");
        assert_eq!(
            [a.local.x.to_bits(), a.local.y.to_bits(), a.local.w.to_bits(), a.local.h.to_bits()],
            [b.local.x.to_bits(), b.local.y.to_bits(), b.local.w.to_bits(), b.local.h.to_bits()],
            "{label}: local rect at {i} ({:?})",
            a.path.as_str(),
        );
        assert_eq!(
            a.target.map(f32::to_bits),
            b.target.map(f32::to_bits),
            "{label}: target rect at {i} ({:?})",
            a.path.as_str(),
        );
    }
    assert_eq!(
        rt_iso.core().focused_input().map(|i| i.edit.text.as_str()),
        rt_full.core().focused_input().map(|i| i.edit.text.as_str()),
        "{label}: focused text mismatch",
    );
    assert_eq!(
        rt_iso
            .core()
            .focused_input()
            .map(|i| (i.edit.anchor, i.edit.focus, i.edit.is_composing())),
        rt_full
            .core()
            .focused_input()
            .map(|i| (i.edit.anchor, i.edit.focus, i.edit.is_composing())),
        "{label}: focused caret/composing mismatch",
    );
    assert_eq!(
        rt_iso.core().ime_area,
        rt_full.core().ime_area,
        "{label}: ime_area mismatch",
    );
    let (iso_inst, full_inst) = (rt_iso.instances(), rt_full.instances());
    assert_eq!(
        iso_inst.len(),
        full_inst.len(),
        "{label}: painted instance count mismatch",
    );
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(iso_inst),
        bytemuck::cast_slice::<_, u8>(full_inst),
        "{label}: painted GPU instances mismatch",
    );
    assert_eq!(
        rt_iso.a11y_json(),
        rt_full.a11y_json(),
        "{label}: a11y_json mismatch",
    );
    assert_eq!(
        rt_iso.paint_keep_mismatches(),
        0,
        "{label}: rt_iso PaintKeep mismatch",
    );
    assert_eq!(
        rt_full.paint_keep_mismatches(),
        0,
        "{label}: rt_full PaintKeep mismatch",
    );
}

#[test]
fn retained_region_explicit_retained_only_typing_and_real_ime_commit_splice_with_full_parity() {
    struct State {
        edit: TextEdit,
        region: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let composer = s
            .region
            .view("composer-region", |s: &State, _| {
                col().key("composer-box").w_full().h_full().children([
                    text_input(&s.edit, editor_font())
                        .key("composer")
                        .size(280.0, 32.0)
                        .on_edit(|a: &mut State| &mut a.edit)
                        .on_input_change(|a: &mut State, tx| {
                            tx.retained_only(a.region.token());
                        })
                        .on_input_selection(|a: &mut State, tx| {
                            tx.retained_only(a.region.token());
                        }),
                    text(format!("len:{}", s.edit.text.len())).key("counter"),
                ])
            })
            .size(300.0, 60.0);
        let mut root = col().key("root").size(360.0, 220.0).child(composer);
        for i in 0..40 {
            root = root.child(
                el().key(format!("chrome-{i}"))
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
            State {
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
    let base_views = views_iso.load(Ordering::Relaxed);

    // 1. Real keystroke typing, backspace, and caret navigation via explicit `tx.retained_only`.
    for (ev, label) in [
        (KeyEvent::from(Key::Text("!".into())), "key insert"),
        (KeyEvent::from(Key::Backspace), "key backspace"),
        (KeyEvent::from(Key::Left), "key left"),
    ] {
        rt_iso.key(ev.clone());
        rt_iso.frame(DT);
        rt_full.key(ev);
        rt_full.core_mut().commit.dirty = true;
        rt_full.frame(DT);
        assert_eq!(
            views_iso.load(Ordering::Relaxed),
            base_views,
            "{label}: explicit retained_only must skip root view()",
        );
        assert_retained_input_parity(&rt_iso, &rt_full, label);
    }
    assert_eq!(rt_iso.retained_stats().splices, 3);
    assert_eq!(rt_iso.retained_stats().fallbacks, 0);

    // 2. Real `Ime::Preedit` dispatch followed by real `Ime::Commit`:
    // Lifting `!inp.edit.is_composing()` allows the `Ime::Commit` transition from a composing
    // focused node to splice cleanly via `CommitKind::Retained` without a `FocusOrIme` fallback.
    let preedit = Ime::Preedit(
        "にほ".into(),
        Some((0, 6)),
        vec![Clause::new(0..6).target()],
    );
    rt_iso.ime(preedit.clone());
    rt_iso.frame(DT);
    rt_full.ime(preedit);
    rt_full.core_mut().commit.dirty = true;
    rt_full.frame(DT);
    assert!(rt_iso.core().focused_input().is_some_and(|i| i.edit.is_composing()));
    assert_retained_input_parity(&rt_iso, &rt_full, "real Ime::Preedit");

    let views_before_commit = views_iso.load(Ordering::Relaxed);
    rt_iso.ime(Ime::Commit("日本".into()));
    rt_iso.frame(DT);
    rt_full.ime(Ime::Commit("日本".into()));
    rt_full.core_mut().commit.dirty = true;
    rt_full.frame(DT);
    assert_eq!(
        views_iso.load(Ordering::Relaxed),
        views_before_commit,
        "real Ime::Commit ending composition must splice via CommitKind::Retained with 0 root views",
    );
    assert_eq!(rt_iso.retained_stats().splices, 4);
    assert_eq!(rt_iso.retained_stats().fallbacks, 0);
    assert!(rt_iso.core().focused_input().is_some_and(|i| !i.edit.is_composing()));
    assert_retained_input_parity(&rt_iso, &rt_full, "real Ime::Commit from composing");
}

#[test]
fn retained_region_ime_preedit_clauses_splice_and_wrap_growth_fails_closed() {
    // 1. Multi-step CJK composition with targeted & non-targeted clauses splices in fixed region
    // with byte-exact painted underline/clause instances and `ime_area`.
    struct FixedState {
        edit: TextEdit,
        region: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn fixed_view(s: &FixedState, _: &mut Cx<FixedState>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let composer = s
            .region
            .view("ime-region", |s: &FixedState, _| {
                row().key("ime-row").w_full().h_full().child(
                    text_input(&s.edit, editor_font())
                        .key("composer")
                        .size(280.0, 48.0)
                        .on_edit(|a: &mut FixedState| &mut a.edit),
                )
            })
            .size(300.0, 56.0);
        let mut root = col().key("root").size(360.0, 200.0).child(composer);
        for i in 0..32 {
            root = root.child(el().key(format!("row-{i}")).size(300.0, 4.0).fill(Color::WHITE));
        }
        root
    }

    let make_fixed = || {
        let views = Arc::new(AtomicUsize::new(0));
        let mut edit = TextEdit::new("hello ");
        edit.focused = true;
        edit.set_caret(6);
        let mut rt = Runtime::new(
            FixedState {
                edit,
                region: RetainedRegion::new(),
                root_views: Arc::clone(&views),
            },
            fixed_view,
            (360.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        (rt, views)
    };

    let (mut rt_iso, views_iso) = make_fixed();
    let (mut rt_full, _) = make_fixed();
    let base_views = views_iso.load(Ordering::Relaxed);

    let steps = [
        (
            Ime::Preedit("に".into(), Some((0, 3)), vec![Clause::new(0..3).target()]),
            "preedit step 1",
            true,
        ),
        (
            Ime::Preedit(
                "にほんご".into(),
                Some((0, 6)),
                vec![Clause::new(0..6).target(), Clause::new(6..12)],
            ),
            "preedit step 2 multi-clause",
            true,
        ),
        (Ime::Commit("日本語".into()), "commit CJK", false),
    ];

    for (idx, (ev, label, expect_composing)) in steps.into_iter().enumerate() {
        let ev_full = ev.clone();
        rt_iso.update_retained(|s, tx| {
            let _ = s.edit.ime(&ev);
            tx.instant();
            s.region.invalidate();
        });
        rt_full.update(|s, tx| {
            let _ = s.edit.ime(&ev_full);
            tx.instant();
        });
        rt_iso.frame(DT);
        rt_full.frame(DT);
        assert_eq!(views_iso.load(Ordering::Relaxed), base_views, "{label}: 0 root views");
        assert_eq!(rt_iso.retained_stats().splices, (idx + 1) as u64);
        assert_eq!(rt_iso.retained_stats().fallbacks, 0);
        assert_eq!(
            rt_iso.core().focused_input().map(|i| i.edit.is_composing()),
            Some(expect_composing),
        );
        assert_retained_input_parity(&rt_iso, &rt_full, label);
    }

    // 2. Auto-height `RetainedRegion`: same-line preedit splices, wrapping preedit falls back
    // cleanly via `LayoutBoundsChanged` and shifts sibling `below`.
    struct AutoState {
        edit: TextEdit,
        region: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn auto_view(s: &AutoState, _: &mut Cx<AutoState>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let box_el = s
            .region
            .view("auto-ime", |s: &AutoState, _| {
                text_input(&s.edit, editor_font())
                    .key("composer")
                    .w(160.0)
                    .on_edit(|a: &mut AutoState| &mut a.edit)
            })
            .w(180.0);
        col()
            .key("root")
            .size(260.0, 240.0)
            .child(box_el)
            .child(el().key("below").size(180.0, 24.0).fill(Color::WHITE))
    }

    let make_auto = || {
        let views = Arc::new(AtomicUsize::new(0));
        let mut edit = TextEdit::new("a");
        edit.focused = true;
        edit.set_caret(1);
        let mut rt = Runtime::new(
            AutoState {
                edit,
                region: RetainedRegion::new(),
                root_views: Arc::clone(&views),
            },
            auto_view,
            (260.0, 240.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        (rt, views)
    };

    let (mut auto_iso, auto_views) = make_auto();
    let (mut auto_full, _) = make_auto();
    let auto_base = auto_views.load(Ordering::Relaxed);
    let below_y0 = node_rect(&auto_iso, "below")[1];

    // Short same-line preedit keeps height unchanged -> splices cleanly.
    let short_pre = Ime::Preedit("b".into(), Some((0, 1)), vec![Clause::new(0..1).target()]);
    auto_iso.update_retained(|s, tx| {
        let _ = s.edit.ime(&short_pre);
        tx.instant();
        s.region.invalidate();
    });
    auto_full.update(|s, tx| {
        let _ = s.edit.ime(&short_pre);
        tx.instant();
    });
    auto_iso.frame(DT);
    auto_full.frame(DT);
    assert_eq!(auto_views.load(Ordering::Relaxed), auto_base);
    assert_eq!(auto_iso.retained_stats().splices, 1);
    assert_eq!(node_rect(&auto_iso, "below")[1], below_y0);
    assert_retained_input_parity(&auto_iso, &auto_full, "auto-height short preedit");

    // Long wrapping preedit grows height -> fails closed via `LayoutBoundsChanged` and shifts `below`.
    let long_text = "wrapping composition text that exceeds one hundred sixty points easily";
    let long_pre = Ime::Preedit(
        long_text.into(),
        Some((0, long_text.len())),
        vec![Clause::new(0..long_text.len()).target()],
    );
    auto_iso.update_retained(|s, tx| {
        let _ = s.edit.ime(&long_pre);
        tx.instant();
        s.region.invalidate();
    });
    auto_full.update(|s, tx| {
        let _ = s.edit.ime(&long_pre);
        tx.instant();
    });
    auto_iso.frame(DT);
    auto_full.frame(DT);
    assert_eq!(auto_views.load(Ordering::Relaxed), auto_base + 1);
    assert_eq!(
        auto_iso.retained_stats().last_fallback,
        Some(RetainedFallbackReason::LayoutBoundsChanged),
    );
    let below_y1 = node_rect(&auto_iso, "below")[1];
    assert!(
        below_y1 > below_y0 + 10.0,
        "wrapping preedit must shift sibling below ({below_y0} -> {below_y1})",
    );
    assert_retained_input_parity(&auto_iso, &auto_full, "auto-height wrapping preedit fallback");
}

#[test]
fn retained_region_on_change_without_retained_only_updates_exterior_sibling_and_reuses_focus_buf() {
    struct State {
        edit: TextEdit,
        exterior_edits: usize,
        region: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        col()
            .key("root")
            .size(320.0, 140.0)
            .child(
                s.region
                    .view("editor-region", |s: &State, _| {
                        text_input(&s.edit, editor_font())
                            .key("editor")
                            .size(280.0, 32.0)
                            .on_edit(|a: &mut State| &mut a.edit)
                            .on_input_change(|a: &mut State, _| {
                                // Mutates exterior state and calls `invalidate()` WITHOUT
                                // `tx.retained_only(...)`: must always rebuild root `view()`.
                                a.exterior_edits += 1;
                                a.region.invalidate();
                            })
                    })
                    .size(300.0, 40.0),
            )
            .child(text(format!("ext:{}", s.exterior_edits)).key("exterior"))
    }

    let views = Arc::new(AtomicUsize::new(0));
    let mut edit = TextEdit::new("hi");
    edit.focused = true;
    edit.set_caret(2);
    let mut rt = Runtime::new(
        State {
            edit,
            exterior_edits: 0,
            region: RetainedRegion::new(),
            root_views: Arc::clone(&views),
        },
        view,
        (320.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // First keystroke populates `kbd.focus_before_commit` once focus is mounted; subsequent
    // commits must reuse that exact String allocation (same pointer and capacity).
    let mut initial_buf = None;
    for (k, ch) in ["a", "b", "c"].into_iter().enumerate() {
        let v_before = views.load(Ordering::Relaxed);
        rt.key(KeyEvent::from(Key::Text(ch.into())));
        rt.frame(DT);
        assert_eq!(
            views.load(Ordering::Relaxed),
            v_before + 1,
            "on_input_change without tx.retained_only must rebuild root view()",
        );
        assert_eq!(node_text(&rt, "exterior"), format!("ext:{}", k + 1));
        let cur_buf = rt
            .core()
            .kbd
            .focus_before_commit
            .as_ref()
            .map(|s| (s.as_ptr().addr(), s.capacity()));
        assert!(cur_buf.is_some());
        if let Some(prev) = initial_buf {
            assert_eq!(
                cur_buf,
                Some(prev),
                "kbd.focus_before_commit must reuse its String allocation across commits",
            );
        } else {
            initial_buf = cur_buf;
        }
    }
}