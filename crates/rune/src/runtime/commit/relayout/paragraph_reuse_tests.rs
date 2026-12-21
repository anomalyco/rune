#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use std::ops::Range;
use std::rc::Rc;

use super::super::memo_reuse::{ReusedSpan, restore_moved_nodes};
use super::super::text_layout::FIT_SLACK;
use crate::runtime::types::Node;
use crate::text::{Alignment, ParagraphLayout, TextHighlight, TextLayout, TextSystem};
use crate::{Align, Color, Cx, El, Env, Runtime, ScrollSpec, TextEdit, TextStyle, col, el, row, text, text_input};

const INTER: &[u8] = include_bytes!("../../../../assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../../assets/IBMPlexMono-Regular.ttf");
const DT: f64 = 1.0 / 60.0;

fn mono_style() -> TextStyle {
    TextStyle::new(13.0, 400.0).lh(20.0).mono()
}

fn test_text_system() -> TextSystem {
    TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn node_of<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a Node {
    rt.core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
}

fn paragraphs_of<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a Rc<ParagraphLayout> {
    match node_of(rt, key).text_layout().expect("text_layout") {
        TextLayout::Paragraphs(pl) => pl,
        _ => panic!("expected TextLayout::Paragraphs on {key:?}"),
    }
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

fn assert_rect_close(a: [f32; 4], b: [f32; 4], label: &str) {
    for (k, (&av, &bv)) in a.iter().zip(&b).enumerate() {
        assert!((av - bv).abs() < 0.05, "{label}[{k}]: {av} != {bv} ({a:?} vs {b:?})");
    }
}

#[test]
fn height_only_and_fixed_width_relayout_preserves_by_line_epoch_and_paint_keep() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mono = mono_style();
        let fixed_pane = col().key("fixed-pane").size(260.0, 180.0).clip_soft(0.0).gap(4.0).children([
            text("fn alpha() {\n    let x = 1;\n    let y = x + 2;\n    x + y\n}")
                .key("fixed-code")
                .font(mono)
                .color(Color::WHITE)
                .w_full()
                .wrap()
                .by_line(),
            text("short\ncentered line")
                .key("fixed-center")
                .font(mono)
                .color(Color::WHITE)
                .w_full()
                .wrap()
                .align(Align::Center)
                .by_line(),
        ]);
        let flex_pane = col().key("flex-pane").grow(1.0).shrink().h_full().child(
            text("first long wrapped line inside a by_line block with enough words to wrap cleanly\nsecond line after break")
                .key("flex-code")
                .font(mono)
                .color(Color::WHITE)
                .w_full()
                .wrap()
                .by_line(),
        );
        row().key("root").w_full().h_full().gap(8.0).children([fixed_pane, flex_pane])
    }

    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let env = Env::new(true, 1.0);
    let mut rt = Runtime::with_text((), view, (640.0, 300.0), env, test_text_system());
    let mut copy_rt = Runtime::with_text((), view, (640.0, 300.0), env, test_text_system());
    rt.set_paint_keep_strict(true);
    copy_rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    copy_rt.frame(0.0);

    assert!(!paragraphs_of(&rt, "fixed-code").waiting());
    assert!(!paragraphs_of(&rt, "fixed-center").waiting());
    assert!(!paragraphs_of(&rt, "flex-code").waiting());

    let fixed_e0 = node_of(&rt, "fixed-code").epoch();
    let fixed_addr0 = node_of(&rt, "fixed-code").text_layout().unwrap().address();
    let center_e0 = node_of(&rt, "fixed-center").epoch();
    let center_addr0 = node_of(&rt, "fixed-center").text_layout().unwrap().address();
    let mut flex_e = node_of(&rt, "flex-code").epoch();
    let flex_addr0 = node_of(&rt, "flex-code").text_layout().unwrap().address();
    let rebuilds0 = rt.stats.rebuilds;

    // 1. Height-only Relayout skips lay_out_text, preserves epochs, and hits PaintKeep.
    for h in [420.0f32, 260.0] {
        rt.set_viewport((640.0, h), 1.0);
        let _ = super::take_lay_out_text_calls();
        rt.frame(DT);
        assert_eq!(rt.stats.layout_commit_kind, Some("relayout"));
        assert_eq!(rt.stats.rebuilds, rebuilds0);
        assert_eq!(super::take_lay_out_text_calls(), 0, "height={h}: 0 lay_out_text calls");
        assert_eq!(rt.paint_keep_mismatches(), 0, "height={h}: PaintKeep mismatch");
        assert_eq!((node_of(&rt, "fixed-code").epoch(), node_of(&rt, "fixed-code").repainted()), (fixed_e0, false));
        assert_eq!(node_of(&rt, "fixed-code").text_layout().unwrap().address(), fixed_addr0);
        assert_eq!((node_of(&rt, "fixed-center").epoch(), node_of(&rt, "fixed-center").repainted()), (center_e0, false));
        assert_eq!(node_of(&rt, "fixed-center").text_layout().unwrap().address(), center_addr0);
        assert_eq!((node_of(&rt, "flex-code").epoch(), node_of(&rt, "flex-code").repainted()), (flex_e, false));
        assert_eq!(node_of(&rt, "flex-code").text_layout().unwrap().address(), flex_addr0);

        copy_rt.set_viewport((640.0, h), 1.0);
        copy_rt.frame(DT);
        assert!(copy_rt.paint_keep_last_kept() > 0, "height={h}: PaintKeep must reuse fixed pane");
    }

    // 2. Width Relayout keeps fixed-width by_line epochs/alignment while invalidating flex-code.
    for w in [480.0f32, 600.0] {
        rt.set_viewport((w, 260.0), 1.0);
        rt.frame(DT);
        assert_eq!(rt.stats.layout_commit_kind, Some("relayout"));
        assert_eq!(rt.stats.rebuilds, rebuilds0);
        assert_eq!(rt.paint_keep_mismatches(), 0, "width={w}: PaintKeep mismatch");
        assert_eq!(node_of(&rt, "fixed-code").epoch(), fixed_e0);
        assert_eq!(node_of(&rt, "fixed-code").text_layout().unwrap().address(), fixed_addr0);
        let center_pl = paragraphs_of(&rt, "fixed-center");
        assert_eq!(node_of(&rt, "fixed-center").epoch(), center_e0);
        assert_eq!(center_pl.align(), Alignment::Center);
        assert_eq!(center_pl.max_width(), Some(260.0 + FIT_SLACK));
        let next_flex_e = node_of(&rt, "flex-code").epoch();
        assert_ne!(next_flex_e, flex_e, "width={w}: resized by_line must bump epoch");
        flex_e = next_flex_e;

        copy_rt.set_viewport((w, 260.0), 1.0);
        copy_rt.frame(DT);
        assert!(copy_rt.paint_keep_last_kept() > 0, "width={w}: fixed pane must keep-copy");
    }

    // 3. restore_moved_nodes preserves ParagraphLayout on !same_box for non-secure nodes,
    //    while clearing Single layouts and secure nodes.
    fn rollback_view(_: &(), _: &mut Cx<()>) -> El {
        col().w(240.0).children([
            text("line one\nline two").key("para").font(mono_style()).w_full().wrap().by_line(),
            text("plain single").key("plain").w_full(),
            text("secret token").key("sec").secure(),
        ])
    }
    let mut rb = Runtime::with_text((), rollback_view, (240.0, 200.0), env, test_text_system());
    rb.frame(0.0);
    let saved_pl = paragraphs_of(&rb, "para").clone();
    let mut old_nodes = rb.core().tree.nodes.clone();
    let idx_of = |key: &str| old_nodes.iter().position(|n| n.key.as_deref() == Some(key)).unwrap();
    let (pi, si, xi) = (idx_of("para"), idx_of("plain"), idx_of("sec"));
    let mut moved_p = Node::take_moved(&mut old_nodes[pi]);
    let mut moved_s = Node::take_moved(&mut old_nodes[si]);
    let mut moved_x = Node::take_moved(&mut old_nodes[xi]);
    let old_geom = rb.core().geom();
    let mut new_ov = crate::runtime::HashMap::default();
    for (m, orig_i) in [(&mut moved_p, pi), (&mut moved_s, si), (&mut moved_x, xi)] {
        let r = rb.core().node_local(orig_i);
        crate::runtime::types::set_local_override(&mut new_ov, m, crate::runtime::MRect::new(r.x, r.y, r.w + 40.0, r.h));
    }
    moved_x.set_text_layout(Some(TextLayout::Paragraphs(saved_pl.clone())));
    let mut new_nodes = vec![moved_p, moved_s, moved_x];
    let spans = [
        ReusedSpan { new_start: 0, old_start: pi, len: 1, same_path: true, moved: true },
        ReusedSpan { new_start: 1, old_start: si, len: 1, same_path: true, moved: true },
        ReusedSpan { new_start: 2, old_start: xi, len: 1, same_path: true, moved: true },
    ];
    let new_geom = crate::runtime::types::NodeGeom::with_overrides(&rb.core().commit.layout, &new_ov);
    restore_moved_nodes(&mut old_nodes, &mut new_nodes, old_geom, new_geom, &spans, &mut Default::default());
    assert!(matches!(
        old_nodes[pi].text_layout(),
        Some(TextLayout::Paragraphs(p)) if p.id() == saved_pl.id()
    ));
    assert!(old_nodes[si].text_layout().is_none());
    assert!(old_nodes[xi].text_layout().is_none());
}

#[test]
fn width_drag_relayout_rebreaks_readonly_by_line_in_place_and_updates_highlights() {
    #[derive(Clone)]
    struct State {
        doc: String,
        top: Range<usize>,
        far: Range<usize>,
    }

    let mut lines: Vec<String> = (0..400).map(|i| format!("let row_{i:03} = {i};")).collect();
    lines[0] = "Primary header line: amber lantern orchard quiet harbor copper meadow signal.".to_owned();
    lines[180] = "Target marker line: velvet compass lantern beacon quartz ripple.".to_owned();
    let doc = lines.join("\n");
    let top_start = doc.find("signal").expect("top highlight token");
    let far_start = doc.find("beacon").expect("far highlight token");
    let state = State {
        top: top_start..top_start + "signal".len(),
        far: far_start..far_start + "beacon".len(),
        doc,
    };

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().key("root").w_full().h_full().child(
            text(s.doc.clone())
                .key("doc")
                .font(mono_style())
                .color(Color::WHITE)
                .w_full()
                .wrap()
                .by_line()
                .text_highlight(TextHighlight::new(s.top.clone(), Color { r: 1.0, g: 0.9, b: 0.2, a: 0.5 }).key("hl-top"))
                .text_highlight(TextHighlight::new(s.far.clone(), Color { r: 0.3, g: 0.8, b: 1.0, a: 0.5 }).key("hl-far")),
        )
    }

    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let env = Env::new(true, 1.0);
    let mut rt = Runtime::with_text(state.clone(), view, (760.0, 160.0), env, test_text_system());
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    rt.frame(DT);

    let (row0_ptr, lines_760, mut prev_epoch) = {
        let n = node_of(&rt, "doc");
        let tl = n.text_layout().expect("doc layout");
        let TextLayout::Paragraphs(pl) = tl else { panic!("expected ParagraphLayout") };
        assert!(pl.waiting(), "400-line mono by_line layout must remain waiting offscreen");
        assert!(pl.paragraphs[0].is_shaped(), "row 0 must be shaped");
        assert!(tl.view().piece_at(state.far.start).shaped, "far highlight paragraph must be prepared");
        (Rc::as_ptr(&pl.paragraphs[0].layout), pl.paragraphs[0].layout.len(), n.epoch())
    };
    let hl_top_760 = rect_of(&rt, "hl-top");
    let hl_far_760 = rect_of(&rt, "hl-far");
    let rebuilds0 = rt.stats.rebuilds;

    for w in [720.0f32, 620.0, 320.0, 760.0] {
        rt.set_viewport((w, 160.0), 1.0);
        rt.frame(DT);
        assert_eq!(rt.stats.layout_commit_kind, Some("relayout"), "w={w}: must stay on Relayout");
        assert_eq!(rt.stats.rebuilds, rebuilds0, "w={w}: must not rebuild");
        assert_eq!(rt.paint_keep_mismatches(), 0, "w={w}: PaintKeep mismatch");

        let n = node_of(&rt, "doc");
        let next_epoch = n.epoch();
        assert_ne!(next_epoch, prev_epoch, "w={w}: re-broken by_line must bump epoch");
        prev_epoch = next_epoch;

        let tl = n.text_layout().expect("doc layout");
        let TextLayout::Paragraphs(pl) = tl else { panic!("expected ParagraphLayout") };
        assert_eq!(
            Rc::as_ptr(&pl.paragraphs[0].layout),
            row0_ptr,
            "w={w}: row 0 Rc<BrokenParagraph> must re-break in place"
        );
        assert!(tl.view().piece_at(state.far.start).shaped, "w={w}: far highlight must stay prepared");

        if (w - 320.0).abs() < 0.01 {
            assert!(pl.paragraphs[0].layout.len() > lines_760, "row 0 must wrap at 320pt");
            let hl_top_320 = rect_of(&rt, "hl-top");
            let hl_far_320 = rect_of(&rt, "hl-far");
            assert!(hl_top_320[1] > hl_top_760[1] + 10.0, "top highlight must move to wrapped line");
            assert!(hl_far_320[1] > hl_far_760[1] + 10.0, "far highlight must shift below wrapped row 0");

            let mut fresh = Runtime::with_text(state.clone(), view, (320.0, 160.0), env, test_text_system());
            fresh.frame(0.0);
            assert_rect_close(rect_of(&rt, "doc"), rect_of(&fresh, "doc"), "doc@320");
            assert_rect_close(hl_top_320, rect_of(&fresh, "hl-top"), "hl-top@320");
            assert_rect_close(hl_far_320, rect_of(&fresh, "hl-far"), "hl-far@320");
        } else if (w - 760.0).abs() < 0.01 {
            assert_eq!(pl.paragraphs[0].layout.len(), lines_760, "reversal to 760pt restores wrap");
            assert_rect_close(rect_of(&rt, "hl-top"), hl_top_760, "hl-top@760");
            assert_rect_close(rect_of(&rt, "hl-far"), hl_far_760, "hl-far@760");
        }
    }
}

#[test]
fn resize_rebuild_reading_window_width_preserves_unchanged_chrome_epochs() {
    fn view(_: &(), cx: &mut Cx<()>) -> El {
        let win_w = cx.window_width();
        let sidebar = col()
            .key("sidebar")
            .size(200.0, 180.0)
            .clip_soft(0.0)
            .fill(Color { r: 0.1, g: 0.1, b: 0.12, a: 1.0 })
            .gap(4.0)
            .children([
                text("Navigation").key("nav-title").w(180.0).color(Color::WHITE),
                text("fn a() {}\nfn b() {}")
                    .key("nav-code")
                    .font(mono_style())
                    .color(Color::WHITE)
                    .w(180.0)
                    .wrap()
                    .by_line(),
            ]);
        let header = row().key("header").w_full().h(28.0).children([
            text(format!("width={win_w:.0}")).key("width-readout").grow(1.0).color(Color::WHITE),
            el().key("right-badge").size(48.0, 20.0).fill(Color::WHITE),
        ]);
        let main = col().key("main").grow(1.0).shrink().h(180.0).child(header);
        row().key("root").w_full().h_full().gap(8.0).children([sidebar, main])
    }

    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let env = Env::new(true, 1.0);
    let mut rt = Runtime::with_text((), view, (600.0, 300.0), env, test_text_system());
    let mut copy_rt = Runtime::with_text((), view, (600.0, 300.0), env, test_text_system());
    rt.set_paint_keep_strict(true);
    copy_rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    copy_rt.frame(0.0);

    let sidebar_e0 = node_of(&rt, "sidebar").epoch();
    let title_e0 = node_of(&rt, "nav-title").epoch();
    let code_e0 = node_of(&rt, "nav-code").epoch();
    let badge_e0 = node_of(&rt, "right-badge").epoch();
    let mut main_e = node_of(&rt, "main").epoch();
    let mut readout_e = node_of(&rt, "width-readout").epoch();
    let mut rebuilds = rt.stats.rebuilds;

    for w in [720.0f32, 520.0] {
        rt.set_viewport((w, 300.0), 1.0);
        rt.frame(DT);
        assert_eq!(rt.stats.layout_commit_kind, Some("rebuild"), "w={w}: reading window_width must rebuild");
        assert_eq!(rt.stats.rebuilds, rebuilds + 1);
        rebuilds = rt.stats.rebuilds;
        assert_eq!(rt.paint_keep_mismatches(), 0, "w={w}: PaintKeep mismatch");

        for (key, expected) in [
            ("sidebar", sidebar_e0),
            ("nav-title", title_e0),
            ("nav-code", code_e0),
            ("right-badge", badge_e0),
        ] {
            let n = node_of(&rt, key);
            assert_eq!((n.epoch(), n.repainted()), (expected, false), "w={w}: {key} must preserve epoch");
        }
        let next_main_e = node_of(&rt, "main").epoch();
        let next_readout_e = node_of(&rt, "width-readout").epoch();
        assert_ne!(next_main_e, main_e, "w={w}: resized main must invalidate epoch");
        assert_ne!(next_readout_e, readout_e, "w={w}: changed width-readout must invalidate epoch");
        main_e = next_main_e;
        readout_e = next_readout_e;

        copy_rt.set_viewport((w, 300.0), 1.0);
        copy_rt.frame(DT);
        assert!(copy_rt.paint_keep_last_kept() > 0, "w={w}: sidebar must keep-copy across resize rebuild");
    }

    // Scale change still disables cross-commit epoch preservation.
    rt.set_viewport((520.0, 300.0), 2.0);
    rt.frame(DT);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert_ne!(node_of(&rt, "sidebar").epoch(), sidebar_e0);
    assert_ne!(node_of(&rt, "nav-title").epoch(), title_e0);
    assert_ne!(node_of(&rt, "nav-code").epoch(), code_e0);
}

#[test]
fn relayout_has_inputs_guard_and_all_moved_spans_parity() {
    struct S {
        with_input: bool,
        edit: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("root").w_full().h_full().child(
            col()
                .key("vp")
                .w_full()
                .grow(1.0)
                .scroll(ScrollSpec::default())
                .child(col().key("list").w_full().children((0..64).map(|i| {
                    if s.with_input && i == 6 {
                        row().key(format!("r{i}")).w_full().h(32.0).child(
                            text_input(&s.edit, TextStyle::new(13.0, 400.0))
                                .key("field")
                                .grow(1.0)
                                .h(24.0)
                                .single_line()
                                .on_edit(|st: &mut S| &mut st.edit),
                        )
                    } else {
                        row()
                            .key(format!("r{i}"))
                            .w_full()
                            .h(32.0)
                            .child(text(format!("row-{i:02}")))
                            .child(text("meta"))
                    }
                }))),
        )
    }

    let make = || {
        Runtime::new(
            S { with_input: false, edit: TextEdit::new("hello") },
            view,
            (600.0, 240.0),
            Env::new(true, 1.0),
        )
    };
    let mut culled = make();
    let mut unculled = make();
    unculled.core_mut().commit.eager_scroll_cull.disable_for_test = true;
    culled.set_paint_keep_strict(true);
    culled.frame(0.0);
    unculled.frame(0.0);
    assert!(culled.core().commit.apply_scratch.prev_summary.flags.inputs.is_empty());

    for (w, invalidate) in [(760.0f32, false), (520.0, false), (680.0, true)] {
        if invalidate {
            culled.core_mut().commit.apply_scratch.prev_summary.invalidate();
        }
        culled.set_viewport((w, 240.0), 1.0);
        unculled.set_viewport((w, 240.0), 1.0);
        culled.frame(DT);
        unculled.frame(DT);
        assert_eq!(culled.stats.layout_commit_kind, Some("relayout"));
        assert_eq!(culled.paint_keep_mismatches(), 0);
        let r50 = culled.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("r50")).unwrap();
        assert_eq!(culled.node_local(r50), unculled.node_local(r50));
        assert_eq!(culled.node_target(r50), unculled.node_target(r50));
    }

    let check_spans = |rt: &Runtime<S>| {
        let core = rt.core();
        let nodes = &core.tree.nodes;
        let stubs: Vec<Node> = nodes.iter().map(Node::moved_stub).collect();
        let (mut fast, mut slow, mut split_fast, mut split_slow) = (Vec::new(), Vec::new(), vec![true; 3], Vec::new());
        super::spans::build_relayout_spans(&stubs, nodes, &core.commit.virtuals, &core.tree.path_ids, &core.tree.node_index, core.commit.eager_scroll_cull.viewports(), true, &mut split_fast, &mut fast);
        super::spans::build_relayout_spans(&stubs, nodes, &core.commit.virtuals, &core.tree.path_ids, &core.tree.node_index, core.commit.eager_scroll_cull.viewports(), false, &mut split_slow, &mut slow);
        assert_eq!(split_fast, vec![true; 3], "all_moved must skip touching split buffer");
        let map = |v: &[ReusedSpan]| -> Vec<_> { v.iter().map(|s| (s.new_start, s.old_start, s.len, s.same_path, s.moved)).collect() };
        assert_eq!(map(&fast), map(&slow));
    };
    check_spans(&culled);

    // Shallow list (`list_idx == 1`, parent == root) with an empty leaf row before a childed row
    // exercises the `!list_deep` split scan in `build_relayout_spans`.
    fn shallow_view(_: &S, _: &mut Cx<S>) -> El {
        col().key("root").w_full().h_full().child(
            col().key("list").w_full().h_full().scroll(ScrollSpec::default()).children((0..48).map(|i| {
                if i == 30 {
                    row().key("r30").w_full().h(32.0)
                } else {
                    row().key(format!("r{i}")).w_full().h(32.0).child(text("x"))
                }
            })),
        )
    }
    let mut shallow = Runtime::new(S { with_input: false, edit: TextEdit::new("") }, shallow_view, (400.0, 160.0), Env::new(true, 1.0));
    shallow.frame(0.0);
    check_spans(&shallow);

    // Adding a text input sets `has_inputs == true` (and fails closed when `prev_summary` is invalid).
    // Use `tx.instant()` so row 6's replaced text nodes unmount immediately instead of lingering as
    // exiting nodes (`live_count != nodes.len()`), which forces `Rebuild` on the next resize.
    culled.update(|s, tx| { s.with_input = true; tx.instant(); });
    unculled.update(|s, tx| { s.with_input = true; tx.instant(); });
    culled.frame(DT);
    unculled.frame(DT);
    assert!(!culled.core().commit.apply_scratch.prev_summary.flags.inputs.is_empty());
    assert_eq!(culled.core().commit.layout.live_count(), culled.core().tree.nodes.len());
    let field_i = culled.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("field")).unwrap();
    let w0 = culled.node_local(field_i).w;
    for (w, invalidate) in [(780.0f32, false), (620.0, true)] {
        if invalidate {
            culled.core_mut().commit.apply_scratch.prev_summary.invalidate();
        }
        culled.set_viewport((w, 240.0), 1.0);
        unculled.set_viewport((w, 240.0), 1.0);
        culled.frame(DT);
        unculled.frame(DT);
        assert_eq!(culled.stats.layout_commit_kind, Some("relayout"));
        assert_eq!(culled.paint_keep_mismatches(), 0);
        let f = node_of(&culled, "field");
        assert!(f.input.is_some() && f.text_layout().is_some());
        if !invalidate {
            assert!(culled.node_local(field_i).w > w0);
        }
        assert_eq!(culled.node_local(field_i), unculled.node_local(field_i));
    }
}
