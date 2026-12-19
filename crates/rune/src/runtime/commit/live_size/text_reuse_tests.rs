//! Parity and in-place `Rc<BrokenParagraph>` reuse tests for `live_size` and `live_text_reflow`
//! interactive divider reflow.

use std::rc::Rc;

use crate::text::Affinity;
use rune_motion::{Spring, Transition};

use crate::color::Color;
use crate::el::{col, el, positioned_text, row, text, text_input};
use crate::text::{ColumnPolicy, InlineBox, TextLayout, TextSystem};
use crate::{
    Align, Cx, El, Env, GrowthSpec, Live, LiveText, PillStyle, PositionedText, Runtime, ScrollSpec,
    Side, TextEdit, TextStyle,
};

const BG: Color = Color { r: 0.1, g: 0.12, b: 0.15, a: 1.0 };
const PANEL: Color = Color { r: 0.18, g: 0.2, b: 0.24, a: 1.0 };
const ACCENT: Color = Color { r: 0.3, g: 0.6, b: 0.95, a: 1.0 };
const WHITE: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };

const PROSE: &str = "Interactive divider resize verifies exact wrapping line breaks, cursor geometry, hit offsets, copy selection, inline pills, and overlays without cloning shaped runs.";

fn node_by_key<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a super::Node {
    let present = rt.core().commit.memo.present_len.min(rt.core().tree.nodes.len());
    rt.core().tree.nodes[..present]
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing present node {key:?}"))
}

fn any_node_by_key<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a super::Node {
    rt.core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

fn make_positioned() -> PositionedText {
    let label = "PDF line one\nPDF line two";
    let mut rects = Vec::with_capacity(label.len());
    let (mut x, mut y) = (8.0_f32, 8.0_f32);
    for c in label.chars() {
        if c == '\n' {
            rects.push([0.0; 4]);
            x = 8.0;
            y += 16.0;
        } else {
            rects.push([x, y, 7.0, 12.0]);
            x += 7.0;
        }
    }
    PositionedText::new(label.to_owned(), rects).view_box(160.0, 44.0)
}

#[derive(Debug, PartialEq)]
struct LineMetricsSnap {
    range: std::ops::Range<usize>,
    advance: u32,
    offset: u32,
    baseline: u32,
    block_min_coord: u32,
    block_max_coord: u32,
}

#[derive(Debug, PartialEq)]
struct TextNodeParity {
    local: [u32; 4],
    target: [u32; 4],
    inset: [u32; 4],
    elided: Option<(usize, usize, usize)>,
    width: u32,
    full_width: u32,
    height: u32,
    lines: Vec<LineMetricsSnap>,
    carets: Vec<[u32; 4]>,
    hits: Vec<(usize, Affinity, Option<usize>)>,
}

fn snapshot_text_parity(nodes: &[super::Node], n: &super::Node, geom: crate::runtime::types::NodeGeom<'_>) -> TextNodeParity {
    let mut lines = Vec::new();
    let mut carets = Vec::new();
    let mut hits = Vec::new();
    let (width, full_width, height) = match n.text_layout() {
        Some(layout) => {
            let flow = layout.view();
            let raw = match layout {
                TextLayout::Single(s) => Some(s),
                TextLayout::Columns(c) => Some(&c.layout),
                TextLayout::Paragraphs(_) | TextLayout::Custom(_) => None,
            };
            if let Some(l) = raw {
                for line in l.lines() {
                    let m = line.metrics();
                    lines.push(LineMetricsSnap {
                        range: line.text_range(),
                        advance: m.advance.to_bits(),
                        offset: m.offset.to_bits(),
                        baseline: m.baseline.to_bits(),
                        block_min_coord: m.block_min_coord.to_bits(),
                        block_max_coord: m.block_max_coord.to_bits(),
                    });
                }
            }
            if let Some(spec) = n.text_spec()
                && !spec.redacted
                && !n.is_secure()
            {
                let content = spec.display_str(n.input.as_deref());
                let len = content.len();
                let mut probes = vec![0usize, len];
                if len > 4 {
                    for frac in [1usize, 2, 3] {
                        let mut b = (len * frac) / 4;
                        while b > 0 && !content.is_char_boundary(b) {
                            b -= 1;
                        }
                        probes.push(b);
                    }
                }
                for at in probes {
                    let bb = flow.caret(at, Affinity::Downstream, 1.5);
                    carets.push([bb.x0.to_bits(), bb.y0.to_bits(), bb.x1.to_bits(), bb.y1.to_bits()]);
                }
                let fw = flow.full_width().max(1.0);
                let fh = flow.height().max(1.0);
                for &(fx, fy) in &[(0.05, 0.15), (0.5, 0.35), (0.85, 0.65), (0.25, 0.9)] {
                    let h = flow.hit(fw * fx, fh * fy);
                    hits.push((h.index, h.side, h.before));
                }
            }
            (flow.width().to_bits(), flow.full_width().to_bits(), flow.height().to_bits())
        }
        None => (0, 0, 0),
    };
    let idx = nodes.iter().position(|x| std::ptr::eq(x, n)).unwrap();
    TextNodeParity {
        local: { let l = geom.local_of(nodes, n); [l.x.to_bits(), l.y.to_bits(), l.w.to_bits(), l.h.to_bits()] },
        target: geom.target(nodes, idx).map(f32::to_bits),
        inset: geom.inset(n).map(f32::to_bits),
        elided: n.elided.map(|e| (e.head, e.tail, e.ellipsis_len)),
        width,
        full_width,
        height,
        lines,
        carets,
        hits,
    }
}

fn assert_full_tree_parity<S: 'static>(a: &Runtime<S>, b: &Runtime<S>, label: &str) {
    assert_eq!(a.stats.commits, b.stats.commits, "{label}: commits");
    let a_present = a.core().commit.memo.present_len.min(a.core().tree.nodes.len());
    let b_present = b.core().commit.memo.present_len.min(b.core().tree.nodes.len());
    assert_eq!(a_present, b_present, "{label}: present_len");
    assert_eq!(a.core().tree.nodes.len(), b.core().tree.nodes.len(), "{label}: total nodes");
    for i in 0..a_present {
        let (na, nb) = (&a.core().tree.nodes[i], &b.core().tree.nodes[i]);
        assert_eq!(na.key, nb.key, "{label}: key at {i}");
        assert_eq!(na.text_epoch(), nb.text_epoch(), "{label}: text_epoch at {i} ({:?})", na.key);
        assert_eq!(snapshot_text_parity(&a.core().tree.nodes, na, a.core().geom()), snapshot_text_parity(&b.core().tree.nodes, nb, b.core().geom()), "{label}: node {i} ({:?})", na.key);
    }
    let (a_els, b_els) = (a.elements(), b.elements());
    assert_eq!(a_els.len(), b_els.len(), "{label}: elements len");
    for (k, (ea, eb)) in a_els.iter().zip(&b_els).enumerate() {
        assert_eq!(
            (&ea.key, ea.rect, ea.target, ea.exiting),
            (&eb.key, eb.rect, eb.target, eb.exiting),
            "{label}: element {k} ({:?})",
            ea.key
        );
    }
    assert_eq!(a.instances.len(), b.instances.len(), "{label}: instances len");
    for (k, (ia, ib)) in a.instances.iter().zip(&b.instances).enumerate() {
        assert_eq!(
            (ia.rect, ia.fill, ia.clip, ia.border, ia.radii, ia.params[1]),
            (ib.rect, ib.fill, ib.clip, ib.border, ib.radii, ib.params[1]),
            "{label}: instance {k}"
        );
    }
}

fn paired_reuse_runtimes<S: 'static>(
    init: impl Fn() -> S,
    view: fn(&S, &mut Cx<S>) -> El,
    viewport: (f32, f32),
) -> (Runtime<S>, Runtime<S>) {
    let mut rt_reuse = Runtime::new(init(), view, viewport, Env::new(true, 1.0));
    let mut rt_legacy = Runtime::new(init(), view, viewport, Env::new(true, 1.0));
    rt_reuse.check_live_only(false);
    rt_legacy.check_live_only(false);
    rt_reuse.set_paint_keep_strict(true);
    rt_legacy.set_paint_keep_strict(true);
    rt_legacy.core_mut().frame.live_size_scratch.disable_text_layout_reuse = true;
    (rt_reuse, rt_legacy)
}

#[test]
fn live_size_divider_sweep_reuses_shaped_text_without_rc_clones_and_matches_fresh_parity() {
    struct App {
        w: Live<f32>,
        fixed_w: Live<f32>,
        live_label: LiveText,
        pos: PositionedText,
        secret_edit: TextEdit,
    }

    fn build_tree(
        side_w: f32,
        fixed_w_val: f32,
        live_w: Option<&Live<f32>>,
        live_fixed_w: Option<&Live<f32>>,
        live_label: Option<&LiveText>,
        pos: &PositionedText,
        secret_edit: &TextEdit,
    ) -> El {
        let mut side = col().key("side").w(side_w).h_full().fill(PANEL).padding(6.0);
        if let Some(lw) = live_w {
            side = side.live_width(lw);
        }
        let mut fixed_pane = col().key("fixed_pane").w(fixed_w_val).h_full().fill(PANEL).padding(6.0).gap(4.0)
            .child(
                text("Untouched fixed sidebar paragraph that wraps once and stays untouched during main drag.")
                    .key("fixed_wrap").wrap().w_full().font(TextStyle::new(13.0, 400.0)).color(WHITE),
            )
            .child(
                text("Untouched truncated label that overflows a narrow sidebar box")
                    .key("fixed_trunc").w_full().truncate().font(TextStyle::new(13.0, 400.0)).color(WHITE),
            );
        if let Some(lfw) = live_fixed_w {
            fixed_pane = fixed_pane.live_width(lfw);
        }
        let live_el = match live_label {
            Some(lt) => text("Live: 0").key("live_txt").live_text(lt).color(WHITE),
            None => text("Live: 0").key("live_txt").color(WHITE),
        };
        let main = col().key("main").grow(1.0).min_w(0.0).h_full().fill(BG).padding(8.0).gap(6.0)
            .child(text(PROSE).key("prose").wrap().w_full().selectable(true).font(TextStyle::new(14.0, 400.0)).color(WHITE))
            .child(text("Short tag").key("short_wrap").wrap().w_full().font(TextStyle::new(13.0, 400.0)).color(WHITE))
            .child(
                text("Message with @pill and trailing words that wrap smoothly across widths")
                    .key("pill_para").wrap().w_full().pill(13..18, PillStyle::default().bg(ACCENT))
                    .font(TextStyle::new(13.0, 400.0)).color(WHITE),
            )
            .child(
                text("Before  after words that wrap with an inline badge child")
                    .key("inline_para").wrap().w_full().font(TextStyle::new(13.0, 400.0)).color(WHITE)
                    .inline(
                        7,
                        InlineBox::new(34.0, 16.0),
                        el().key("chip").fill(ACCENT).radius(3.0).child(text("OK").key("chip_txt").color(WHITE)),
                    ),
            )
            .child(
                text("Final line status with trailing pill badge attached")
                    .key("trailing_para").wrap().w_full().font(TextStyle::new(13.0, 400.0)).color(WHITE)
                    .trailing_on_last_line(
                        6.0,
                        el().key("trail_badge").size(32.0, 14.0).fill(PANEL)
                            .child(text("12:00").key("trail_txt").color(WHITE)),
                    ),
            )
            .child(
                text("Single-line truncated header that clips cleanly as the pane shrinks")
                    .key("trunc").w_full().truncate().font(TextStyle::new(13.0, 400.0)).color(WHITE),
            )
            .child(
                text("Clamped two-line summary with enough words to overflow and ellipsize on narrower widths.")
                    .key("clamped").wrap().w_full().max_lines(2).font(TextStyle::new(13.0, 400.0)).color(WHITE),
            )
            .child(
                text("Column one and column two flow together across resize sweeps without cloning shaped runs.")
                    .key("cols_txt").wrap().w_full().h(48.0)
                    .text_columns_with(2, 10.0, ColumnPolicy::Sequential)
                    .font(TextStyle::new(12.0, 400.0)).color(WHITE),
            )
            .child(live_el)
            .child(positioned_text(pos).key("pos_txt").size(160.0, 44.0))
            .child(text("Hidden secret label that wraps when narrow").key("sec_label").wrap().w_full().secure().color(WHITE))
            .child(text_input(secret_edit, TextStyle::new(13.0, 400.0)).key("sec_input").w_full().secure())
            .child(el().key("trig").size(48.0, 20.0).fill(ACCENT));

        let popover = col().key("fit_pop").w(180.0).h(44.0).fill(WHITE)
            .child(text("Clamped overlay text that wraps").key("pop_txt").wrap().w_full().color(BG))
            .anchored_fit("trig", Side::Right, Align::Start, 4.0);

        el().w_full().h_full()
            .child(row().w_full().h_full().child(side).child(fixed_pane).child(main))
            .child(popover)
    }

    fn live_view(s: &App, _: &mut Cx<App>) -> El {
        build_tree(100.0, 150.0, Some(&s.w), Some(&s.fixed_w), Some(&s.live_label), &s.pos, &s.secret_edit)
    }

    struct RefApp {
        w: f32,
        pos: PositionedText,
        secret_edit: TextEdit,
    }
    fn ref_view(s: &RefApp, _: &mut Cx<RefApp>) -> El {
        build_tree(s.w, 150.0, None, None, None, &s.pos, &s.secret_edit)
    }

    let viewport = (760.0, 620.0);
    let make_app = || App {
        w: Live::new(100.0),
        fixed_w: Live::new(150.0),
        live_label: LiveText::new("Live: 0"),
        pos: make_positioned(),
        secret_edit: TextEdit::new("hunter2-secret").secure(),
    };
    let (mut rt, mut rt_legacy) = paired_reuse_runtimes(make_app, live_view, viewport);
    rt.frame(0.0);
    rt_legacy.frame(0.0);

    let commits0 = rt.stats.commits;
    let prose_ptr0 = Rc::as_ptr(node_by_key(&rt, "prose").text_layout().unwrap().single().unwrap());
    let pill_ptr0 = Rc::as_ptr(node_by_key(&rt, "pill_para").text_layout().unwrap().single().unwrap());
    let inline_ptr0 = Rc::as_ptr(node_by_key(&rt, "inline_para").text_layout().unwrap().single().unwrap());
    let cols_ptr0 = Rc::as_ptr(&node_by_key(&rt, "cols_txt").text_layout().unwrap().columns().unwrap().layout);
    let fixed_rc = node_by_key(&rt, "fixed_wrap").text_layout().unwrap().single().unwrap().clone();
    let fixed_epoch0 = node_by_key(&rt, "fixed_wrap").epoch;
    let short_epoch0 = node_by_key(&rt, "short_wrap").epoch;

    // A -> B -> C -> B -> A interactive divider sweep.
    let sweep = [140.0_f32, 200.0, 260.0, 320.0, 360.0, 260.0, 180.0, 100.0];
    let mut legacy_cloned = false;
    let mut prev_legacy_ptr = Rc::as_ptr(node_by_key(&rt_legacy, "prose").text_layout().unwrap().single().unwrap());
    let mut cached_after_first = 0usize;
    let mut peak_outward = 0usize;

    for (idx, &w) in sweep.iter().enumerate() {
        rt.state.w.set(w);
        rt_legacy.state.w.set(w);
        rt.frame(1.0 / 165.0);
        rt_legacy.frame(1.0 / 165.0);
        let now_cached = rt.text.cached_layout_count();
        if idx == 0 {
            cached_after_first = now_cached;
            peak_outward = now_cached;
        } else if idx <= 4 {
            assert!(
                now_cached <= cached_after_first + 6,
                "w={w}: layout cache exceeded outward warm bound: after_first={cached_after_first}, now={now_cached}",
            );
            peak_outward = peak_outward.max(now_cached);
        } else {
            assert!(
                now_cached <= peak_outward,
                "w={w}: layout cache must not grow across return sweep: peak_outward={peak_outward}, now={now_cached}",
            );
        }

        assert_eq!(rt.stats.commits, commits0, "w={w}: 0 commits");
        assert_eq!(rt.text.shaped, rt_legacy.text.shaped, "w={w}: zero extra shapes vs legacy");
        assert_eq!(rt.paint_keep_mismatches(), 0, "w={w}: strict PaintKeep");

        // Wrapped prose, pill, inline, and multi-column layouts reuse their exact Rc<Layout> in place.
        assert_eq!(Rc::as_ptr(node_by_key(&rt, "prose").text_layout().unwrap().single().unwrap()), prose_ptr0, "w={w}: prose in-place");
        assert_eq!(Rc::as_ptr(node_by_key(&rt, "pill_para").text_layout().unwrap().single().unwrap()), pill_ptr0, "w={w}: pill in-place");
        assert_eq!(Rc::as_ptr(node_by_key(&rt, "inline_para").text_layout().unwrap().single().unwrap()), inline_ptr0, "w={w}: inline in-place");
        assert_eq!(Rc::as_ptr(&node_by_key(&rt, "cols_txt").text_layout().unwrap().columns().unwrap().layout), cols_ptr0, "w={w}: columns in-place");

        let cur_legacy_ptr = Rc::as_ptr(node_by_key(&rt_legacy, "prose").text_layout().unwrap().single().unwrap());
        if cur_legacy_ptr != prev_legacy_ptr {
            legacy_cloned = true;
            prev_legacy_ptr = cur_legacy_ptr;
        }

        // Untouched fixed pane and single-line wrapped label keep layout identity & PaintKeep epoch.
        assert!(Rc::ptr_eq(node_by_key(&rt, "fixed_wrap").text_layout().unwrap().single().unwrap(), &fixed_rc));
        assert_eq!(node_by_key(&rt, "fixed_wrap").epoch, fixed_epoch0);
        assert_eq!(node_by_key(&rt, "short_wrap").epoch, short_epoch0, "w={w}: single-line hit keeps PaintKeep epoch");
        assert_eq!(
            Rc::strong_count(node_by_key(&rt, "sec_label").text_layout().unwrap().single().unwrap()),
            1,
            "w={w}: secure label must stay unique"
        );

        assert_full_tree_parity(&rt, &rt_legacy, &format!("reuse vs legacy w={w}"));

        // Fresh cold full-traversal parity at A, B, C, and restored A.
        if matches!(w as i32, 100 | 260 | 360) {
            let mut fresh = Runtime::new(
                RefApp { w, pos: make_positioned(), secret_edit: TextEdit::new("hunter2-secret").secure() },
                ref_view,
                viewport,
                Env::new(true, 1.0),
            );
            fresh.frame(0.0);
            for key in [
                "prose", "short_wrap", "pill_para", "inline_para", "chip", "trailing_para",
                "trail_badge", "trunc", "clamped", "cols_txt", "pos_txt", "sec_label", "sec_input",
                "fit_pop", "pop_txt",
            ] {
                assert_eq!(
                    snapshot_text_parity(&rt.core().tree.nodes, node_by_key(&rt, key), rt.core().geom()),
                    snapshot_text_parity(&fresh.core().tree.nodes, node_by_key(&fresh, key), fresh.core().geom()),
                    "w={w}: {key} diverged from fresh cold traversal"
                );
            }
        }
    }

    assert!(legacy_cloned, "legacy shared-measure path must have cloned prose Rc");
    assert!(
        rt.text.cached_layout_count() < rt_legacy.text.cached_layout_count(),
        "reuse must hold fewer cached layouts than legacy cloning: reuse={}, legacy={}",
        rt.text.cached_layout_count(),
        rt_legacy.text.cached_layout_count()
    );

    // Selection / copy parity after width reversal A -> B -> A.
    let p_rect = rect_of(&rt, "prose");
    let drag_y = p_rect[1] + 6.0;
    for r in [&mut rt, &mut rt_legacy] {
        r.pointer_down(p_rect[0] + 2.0, drag_y);
        r.frame(0.0);
        r.pointer_move(p_rect[0] + 120.0, drag_y);
        r.frame(0.0);
        r.pointer_up(p_rect[0] + 120.0, drag_y);
        r.frame(0.0);
    }
    let copied = rt.selected_text().expect("selection on prose after sweep");
    assert!(!copied.is_empty());
    assert_eq!(rt.selected_text(), rt_legacy.selected_text(), "copy/selection text parity");

    // Untouched fixed pane layout stays live across `rest()` (`touch_kept_layouts`), so resizing
    // `fixed_pane` after `rest()` re-breaks `fixed_wrap` in place without reshaping or cloning.
    drop(fixed_rc);
    let fixed_ptr0 = Rc::as_ptr(node_by_key(&rt, "fixed_wrap").text_layout().unwrap().single().unwrap());
    rt.rest();
    rt.state.fixed_w.set(110.0);
    rt.frame(1.0 / 165.0);
    assert_eq!(
        Rc::as_ptr(node_by_key(&rt, "fixed_wrap").text_layout().unwrap().single().unwrap()),
        fixed_ptr0,
        "post-rest fixed_pane resize must re-break fixed_wrap in place"
    );
}

#[test]
fn live_size_preserves_exiting_node_layouts_even_when_sharing_text_with_resized_sibling() {
    const SHARED: &str = "Shared paragraph text held simultaneously by an exiting node and a live-resized sibling pane.";

    struct S { w: Live<f32>, show_exiting: bool }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut main = col().key("main").grow(1.0).min_w(0.0).h_full().fill(BG).padding(8.0).gap(6.0)
            .child(text(SHARED).key("live_para").wrap().w_full().color(WHITE));
        if s.show_exiting {
            main = main
                .child(text(SHARED).key("exit_shared").wrap().w_full().color(WHITE).transition(Transition::opacity()))
                .child(
                    text("Standalone exiting paragraph keeping its pre-exit layout")
                        .key("exit_only").wrap().w_full().color(WHITE).transition(Transition::opacity()),
                );
        }
        row().w_full().h_full()
            .child(el().key("side").w(120.0).h_full().live_width(&s.w).fill(PANEL))
            .child(main)
    }

    let (mut rt, mut rt_legacy) = paired_reuse_runtimes(|| S { w: Live::new(120.0), show_exiting: true }, view, (560.0, 320.0));
    rt.frame(0.0);
    rt_legacy.frame(0.0);

    rt.update(|s, _| s.show_exiting = false);
    rt_legacy.update(|s, _| s.show_exiting = false);
    rt.frame(1.0 / 60.0);
    rt_legacy.frame(1.0 / 60.0);

    let exit_shared_rc = any_node_by_key(&rt, "exit_shared").text_layout().unwrap().single().unwrap().clone();
    let exit_only_rc = any_node_by_key(&rt, "exit_only").text_layout().unwrap().single().unwrap().clone();
    let exit_shared_snap = snapshot_text_parity(&rt.core().tree.nodes, any_node_by_key(&rt, "exit_shared"), rt.core().geom());
    let exit_only_snap = snapshot_text_parity(&rt.core().tree.nodes, any_node_by_key(&rt, "exit_only"), rt.core().geom());
    let commits_exit = rt.stats.commits;
    let shaped_exit = rt.text.shaped;

    let mut live_ptr_after_first = None;
    for w in [180.0_f32, 240.0, 300.0, 220.0, 140.0] {
        rt.state.w.set(w);
        rt_legacy.state.w.set(w);
        rt.frame(1.0 / 165.0);
        rt_legacy.frame(1.0 / 165.0);

        assert_eq!(rt.stats.commits, commits_exit, "exit drag w={w}: 0 commits");
        assert_eq!(rt.text.shaped, shaped_exit, "exit drag w={w}: zero reshapes");
        assert_eq!(rt.paint_keep_mismatches(), 0, "exit drag w={w}: PaintKeep");

        let es = any_node_by_key(&rt, "exit_shared");
        let eo = any_node_by_key(&rt, "exit_only");
        assert!(Rc::ptr_eq(es.text_layout().unwrap().single().unwrap(), &exit_shared_rc));
        assert!(Rc::ptr_eq(eo.text_layout().unwrap().single().unwrap(), &exit_only_rc));
        assert_eq!(snapshot_text_parity(&rt.core().tree.nodes, es, rt.core().geom()), exit_shared_snap, "exit_shared layout must never mutate");
        assert_eq!(snapshot_text_parity(&rt.core().tree.nodes, eo, rt.core().geom()), exit_only_snap, "exit_only layout must never mutate");

        let cur_ptr = Rc::as_ptr(node_by_key(&rt, "live_para").text_layout().unwrap().single().unwrap());
        assert_ne!(cur_ptr, Rc::as_ptr(&exit_shared_rc), "live_para must not mutate shared exiting layout");
        if let Some(expected) = live_ptr_after_first {
            assert_eq!(cur_ptr, expected, "w={w}: live_para must reuse its detached Rc in place");
        } else {
            live_ptr_after_first = Some(cur_ptr);
        }
        assert_full_tree_parity(&rt, &rt_legacy, &format!("exit drag w={w}"));
    }
}

#[test]
fn live_size_text_reuse_matches_legacy_across_stale_font_epoch_retry() {
    struct S { w: Live<f32> }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let main = col().key("main").grow(1.0).min_w(0.0).h_full().fill(BG).padding(8.0).gap(6.0)
            .child(text(PROSE).key("prose").wrap().w_full().color(WHITE))
            .child(
                text("Prefix  inline retry check").key("inline_retry").wrap().w_full().color(WHITE)
                    .inline(7, InlineBox::new(22.0, 14.0), el().key("retry_chip").fill(ACCENT)),
            )
            .child(text("Shared text and aspect fit").key("text_and_fit").wrap().aspect_fit(2.0).fill(PANEL).color(WHITE));
        row().w_full().h_full()
            .child(el().key("side").w(120.0).h_full().live_width(&s.w).fill(PANEL))
            .child(main)
    }

    let (mut rt, mut rt_legacy) = paired_reuse_runtimes(|| S { w: Live::new(120.0) }, view, (520.0, 320.0));
    rt.frame(0.0);
    rt_legacy.frame(0.0);

    let commits0 = rt.stats.commits;
    let prose_epoch0 = node_by_key(&rt, "prose").epoch;
    rt.core_mut().frame.live_size_scratch.bump_epoch_once_in_relayout = true;
    rt_legacy.core_mut().frame.live_size_scratch.bump_epoch_once_in_relayout = true;
    rt.state.w.set(220.0);
    rt_legacy.state.w.set(220.0);
    rt.frame(1.0 / 165.0);
    rt_legacy.frame(1.0 / 165.0);

    assert_eq!(rt.stats.commits, commits0);
    assert_eq!(rt.core().frame.live_size_scratch.retry_merge_runs, 1);
    assert_eq!(rt_legacy.core().frame.live_size_scratch.retry_merge_runs, 1);
    assert_ne!(node_by_key(&rt, "prose").epoch, prose_epoch0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert_full_tree_parity(&rt, &rt_legacy, "stale font epoch retry");
}

#[test]
fn live_text_reflow_subtree_reuses_sibling_wrapped_text_without_clones() {
    struct S { badge: LiveText }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        el().w_full().h_full().fill(BG).padding(8.0).child(
            row().key("box").size(420.0, 120.0).gap(8.0).padding(6.0).fill(PANEL)
                .child(text("Idle").key("badge").live_text_reflow(&s.badge).color(WHITE))
                .child(text(PROSE).key("sib_wrap").grow(1.0).min_w(0.0).wrap().color(WHITE)),
        )
    }

    let (mut rt, mut rt_legacy) = paired_reuse_runtimes(|| S { badge: LiveText::new("Idle") }, view, (480.0, 200.0));
    rt.frame(0.0);
    rt_legacy.frame(0.0);

    let commits0 = rt.stats.commits;
    let sib_ptr0 = Rc::as_ptr(node_by_key(&rt, "sib_wrap").text_layout().unwrap().single().unwrap());
    let mut cached_after_first = 0usize;

    for (idx, label) in ["Running long task...", "Done", "Verifying step 42", "Idle"].into_iter().enumerate() {
        assert!(rt.state.badge.set_instant(label));
        assert!(rt_legacy.state.badge.set_instant(label));
        rt.frame(1.0 / 165.0);
        rt_legacy.frame(1.0 / 165.0);
        if idx == 0 {
            cached_after_first = rt.text.cached_layout_count();
        } else {
            assert!(
                rt.text.cached_layout_count() <= cached_after_first + 1,
                "label={label}: subtree reflow cache must not grow"
            );
        }
        assert_eq!(rt.stats.commits, commits0, "label={label}: 0 commits");
        assert_eq!(
            Rc::as_ptr(node_by_key(&rt, "sib_wrap").text_layout().unwrap().single().unwrap()),
            sib_ptr0,
            "label={label}: subtree reflow sibling must re-break in place without cloning"
        );
        assert_eq!(rt.paint_keep_mismatches(), 0, "label={label}: strict PaintKeep");
        assert_full_tree_parity(&rt, &rt_legacy, &format!("subtree reflow {label}"));
    }
}

#[test]
fn live_size_text_reuse_matches_legacy_for_both_virtual_remount_paths_and_scroll_anchor() {
    // Path 1: Immediate `live_width` + `live_height` on `virtual_rows` with growth rows.
    struct S { w: Live<f32>, h: Live<f32> }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        row().w_full().h_full()
            .child(el().key("side").w(120.0).h_full().live_width(&s.w).fill(PANEL))
            .child(
                col().key("vp").grow(1.0).min_w(0.0).h(220.0).live_height(&s.h)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col().key("vlist").w_full().gap(4.0).growth(GrowthSpec::default()).virtual_rows(
                            120,
                            36.0,
                            |_: &S, i| format!("vr_{i}").into(),
                            |_: &S, i| {
                                col().w_full().padding(4.0).fill(PANEL).child(
                                    text(format!("Virtual row {i}: wrapped transcript message rebreaking in place during divider drag."))
                                        .key(format!("vtxt_{i}")).wrap().w_full().font(TextStyle::new(13.0, 400.0)).color(WHITE),
                                )
                            },
                        ),
                    ),
            )
    }

    let (mut rt, mut rt_legacy) = paired_reuse_runtimes(|| S { w: Live::new(120.0), h: Live::new(220.0) }, view, (560.0, 820.0));
    rt.frame(0.0);
    rt_legacy.frame(0.0);
    while rt.animating || rt_legacy.animating {
        rt.frame(1.0 / 60.0);
        rt_legacy.frame(1.0 / 60.0);
    }
    rt.update(|_, tx| tx.scroll_to_y("vp", 600.0));
    rt_legacy.update(|_, tx| tx.scroll_to_y("vp", 600.0));
    rt.frame(1.0 / 60.0);
    rt_legacy.frame(1.0 / 60.0);
    while rt.animating || rt_legacy.animating {
        rt.frame(1.0 / 60.0);
        rt_legacy.frame(1.0 / 60.0);
    }

    let scroll_of = |r: &Runtime<S>| {
        let s = r.core().scroll_samples().into_iter().find(|p| p.path.ends_with("vp")).expect("vp");
        (s.offset_y, s.max_y, s.pinned)
    };
    let commits_drag = rt.stats.commits;
    let sample_key = rt.core().tree.nodes.iter()
        .find_map(|n| n.key.as_deref().filter(|k| k.starts_with("vtxt_")).map(str::to_owned))
        .expect("mounted virtual text row");
    let sample_ptr0 = Rc::as_ptr(node_by_key(&rt, &sample_key).text_layout().unwrap().single().unwrap());

    for w in [160.0_f32, 220.0, 280.0, 200.0, 120.0] {
        rt.state.w.set(w);
        rt_legacy.state.w.set(w);
        rt.frame(1.0 / 165.0);
        rt_legacy.frame(1.0 / 165.0);
        assert_eq!(scroll_of(&rt), scroll_of(&rt_legacy), "virtual drag scroll anchor w={w}");
        assert_full_tree_parity(&rt, &rt_legacy, &format!("virtual drag w={w}"));
        if rt.stats.commits == commits_drag
            && let Some(n) = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(sample_key.as_str()))
        {
            assert_eq!(
                Rc::as_ptr(n.text_layout().unwrap().single().unwrap()),
                sample_ptr0,
                "w={w}: mounted virtual row text must reuse Rc in place"
            );
        }
    }

    let commits_before = rt.stats.commits;
    rt.state.h.set(760.0);
    rt_legacy.state.h.set(760.0);
    rt.frame(1.0 / 165.0);
    rt_legacy.frame(1.0 / 165.0);
    assert!(rt.stats.commits > commits_before, "immediate live_height crossing must trigger virtual commit");
    assert_eq!(scroll_of(&rt), scroll_of(&rt_legacy), "post-remount scroll anchor");
    assert_full_tree_parity(&rt, &rt_legacy, "immediate virtual remount");

    // Path 2: Smoothed spring `live_height` (`apply_animated_live_sizes` -> `finish_live_size_in_motion`).
    struct SmoothS { h: Live<f32> }
    fn smooth_view(s: &SmoothS, _: &mut Cx<SmoothS>) -> El {
        col().w_full().h_full().child(
            col().key("vp").w_full().h(90.0).live_height(s.h.smooth(Spring::new(0.08, 0.0)))
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col().key("vlist").w_full().growth(GrowthSpec::default()).virtual_rows(
                        120,
                        28.0,
                        |_: &SmoothS, i| format!("svr_{i}").into(),
                        |_: &SmoothS, i| {
                            row().w_full().h(28.0).fill(PANEL).child(
                                text(format!("Smoothed row {i} with wrapped text content")).wrap().w_full().color(WHITE),
                            )
                        },
                    ),
                ),
        )
    }

    let (mut srt, mut srt_legacy) = paired_reuse_runtimes(|| SmoothS { h: Live::new(90.0) }, smooth_view, (320.0, 800.0));
    srt.frame(0.0);
    srt_legacy.frame(0.0);
    while srt.animating || srt_legacy.animating {
        srt.frame(1.0 / 60.0);
        srt_legacy.frame(1.0 / 60.0);
    }
    srt.state.h.set(740.0);
    srt_legacy.state.h.set(740.0);
    for step in 0..24 {
        srt.frame(1.0 / 60.0);
        srt_legacy.frame(1.0 / 60.0);
        assert!(!srt.core().virtual_viewport_uncovered(), "step {step}: smoothed virtual viewport uncovered");
        assert_full_tree_parity(&srt, &srt_legacy, &format!("smoothed virtual remount step={step}"));
    }
}

#[test]
fn shape_repeat_max_content_probe_keeps_definite_layout_eligible_for_in_place_rebreak() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let sample = "Flex item paragraph probed at MaxContent and then re-broken at consecutive definite widths.";

    // Commit g: MaxContent -> Definite(240.0) moves in place.
    let probe0 = text.layout_rich(sample, &[], style, 1.0, None);
    let ptr0 = Rc::as_ptr(&probe0);
    drop(probe0);
    let def0 = text.layout_rich(sample, &[], style, 1.0, Some(240.0));
    assert_eq!(Rc::as_ptr(&def0), ptr0);
    drop(def0);
    text.end_commit();

    // Commit g+1: repeat MaxContent probe must NOT overwrite `shapes[sk]` with the REPEAT_PROBE
    // entry, so the immediately following Definite(180.0) re-breaks `ptr0` in place with 0 extra clones.
    let probe1 = text.layout_rich(sample, &[], style, 1.0, None);
    assert_eq!(probe1.len(), 1);
    drop(probe1);
    let def1 = text.layout_rich(sample, &[], style, 1.0, Some(180.0));
    assert_eq!(Rc::as_ptr(&def1), ptr0, "Definite(180.0) after repeat MaxContent must reuse ptr0 in place");
    assert_eq!(text.shaped, 1);
    assert_eq!(text.cached_layout_count(), 2, "must hold only repeat MaxContent + active Definite");
    drop(def1);
    text.end_commit();

    // Commit g+2: reversal back to Definite(240.0) hits cached MaxContent (0 rebreak) and moves ptr0 in place.
    let rebroken_before = text.rebroken;
    let probe2 = text.layout_rich(sample, &[], style, 1.0, None);
    assert_eq!(text.rebroken, rebroken_before, "cached MaxContent probe must hit without rebreak");
    drop(probe2);
    let def2 = text.layout_rich(sample, &[], style, 1.0, Some(240.0));
    assert_eq!(Rc::as_ptr(&def2), ptr0, "width reversal A -> B -> A must reuse ptr0 in place");
    assert_eq!(text.shaped, 1);
    assert_eq!(text.cached_layout_count(), 2);

    // Bit-exact match against a cold TextSystem laid out directly at Definite(240.0).
    let mut cold = TextSystem::default();
    let reference = cold.layout_rich(sample, &[], style, 1.0, Some(240.0));
    assert_eq!(def2.len(), reference.len());
    assert_eq!(def2.width().to_bits(), reference.width().to_bits());
    assert_eq!(def2.full_width().to_bits(), reference.full_width().to_bits());
    assert_eq!(def2.height().to_bits(), reference.height().to_bits());
    for (a, b) in def2.lines().zip(reference.lines()) {
        assert_eq!(a.text_range(), b.text_range());
        assert_eq!(a.metrics().advance.to_bits(), b.metrics().advance.to_bits());
    }
}