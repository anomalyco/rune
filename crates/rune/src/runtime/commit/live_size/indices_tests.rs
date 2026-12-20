//! Parity and retry tests for bounded [`super::LiveSizeScratch`] indexed text / `aspect_fit`
//! scans during in-place `live_size` and `live_text_reflow` passes.

use crate::color::Color;
use crate::el::{col, el, row, text};
use crate::render::cpu_boot::{self, Scene as CpuScene, Target};
use crate::{Align, Cx, El, Env, GrowthSpec, InlineBox, Live, LiveText, Runtime, ScrollSpec, Side, TextStyle};

const BG: Color = Color { r: 0.1, g: 0.12, b: 0.15, a: 1.0 };
const PANEL: Color = Color { r: 0.18, g: 0.2, b: 0.24, a: 1.0 };
const ACCENT: Color = Color { r: 0.3, g: 0.6, b: 0.95, a: 1.0 };
const WHITE: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

fn node_by_key<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a super::Node {
    let present = rt.core().commit.memo.present_len.min(rt.core().tree.nodes.len());
    rt.core().tree.nodes[..present]
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing present node {key:?}"))
}

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let scene = CpuScene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), [0.0, 0.0, 0.0, 1.0]).srgb_blend(true).spatial_nodes(rt.spatial_nodes());
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

fn paired_runtimes<S: 'static>(
    init: impl Fn() -> S,
    view: fn(&S, &mut Cx<S>) -> El,
    viewport: (f32, f32),
) -> (Runtime<S>, Runtime<S>) {
    let mut rt_idx = Runtime::new(init(), view, viewport, Env::new(true, 1.0));
    let mut rt_full = Runtime::new(init(), view, viewport, Env::new(true, 1.0));
    rt_idx.check_live_only(false);
    rt_full.check_live_only(false);
    rt_full.core_mut().frame.live_size_scratch.force_full_scan = true;
    (rt_idx, rt_full)
}

fn assert_live_size_parity<S: 'static>(rt_idx: &Runtime<S>, rt_full: &Runtime<S>, label: &str) {
    assert_eq!(rt_idx.stats.commits, rt_full.stats.commits, "{label}: commits");
    assert_eq!(rt_idx.stats.relayouts, rt_full.stats.relayouts, "{label}: relayouts");
    let idx_present = rt_idx.core().commit.memo.present_len.min(rt_idx.core().tree.nodes.len());
    let full_present = rt_full.core().commit.memo.present_len.min(rt_full.core().tree.nodes.len());
    assert_eq!(idx_present, full_present, "{label}: present_len");
    assert_eq!(rt_idx.core().tree.nodes.len(), rt_full.core().tree.nodes.len(), "{label}: total nodes");
    for i in 0..idx_present {
        let (a, b) = (&rt_idx.core().tree.nodes[i], &rt_full.core().tree.nodes[i]);
        assert_eq!(
            (&a.key, rt_idx.core().node_local_of(a), rt_idx.core().node_target(i), rt_idx.core().node_inset(a), a.text_epoch()),
            (&b.key, rt_full.core().node_local_of(b), rt_full.core().node_target(i), rt_full.core().node_inset(b), b.text_epoch()),
            "{label}: node {i} ({:?})",
            a.key
        );
    }
    let (idx_els, full_els) = (rt_idx.elements(), rt_full.elements());
    assert_eq!(idx_els.len(), full_els.len(), "{label}: elements len");
    for (k, (a, b)) in idx_els.iter().zip(&full_els).enumerate() {
        assert_eq!((&a.key, a.rect, a.target, a.exiting), (&b.key, b.rect, b.target, b.exiting), "{label}: element {k}");
    }
    assert_eq!(rt_idx.instances.len(), rt_full.instances.len(), "{label}: instance len");
    for (k, (a, b)) in rt_idx.instances.iter().zip(&rt_full.instances).enumerate() {
        assert_eq!(
            (a.rect, a.fill, a.clip, a.border, a.radii, a.params[1]),
            (b.rect, b.fill, b.clip, b.border, b.radii, b.params[1]),
            "{label}: instance {k}"
        );
    }
}

#[test]
fn live_size_indexed_drag_matches_full_scan_with_text_wrap_aspect_fit_inline_and_overlay() {
    struct S { w: Live<f32> }
    const PROSE: &str = "Interactive divider resize checks wrapping paragraphs, inline chips, trailing badges, aspect-fit boxes, and clamped overlays on every single frame.";

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut side = col().key("side").w(140.0).h_full().live_width(&s.w).fill(PANEL).padding(8.0).gap(4.0);
        for i in 0..24 {
            side = side.child(
                row().key(format!("spacer_{i}")).w_full().h(6.0).gap(4.0)
                    .child(el().size(12.0, 6.0).fill(ACCENT))
                    .child(el().grow(1.0).h(6.0).fill(BG)),
            );
        }
        side = side.child(col().w_full().h(100.0).child(el().key("side_fit").aspect_fit(2.0).fill(ACCENT)));
        let main = col().key("main").grow(1.0).min_w(0.0).h_full().fill(BG).padding(10.0).gap(8.0)
            .child(text(PROSE).key("prose").wrap().w_full().font(TextStyle::new(14.0, 400.0)).color(WHITE))
            .child(
                text("Prefix  suffix words that rewrap with inline child")
                    .key("inline_para").wrap().w_full().font(TextStyle::new(13.0, 400.0)).color(WHITE)
                    .inline(7, InlineBox::new(24.0, 14.0), el().key("chip").fill(ACCENT).radius(3.0)),
            )
            .child(
                text("Status text with trailing badge on the final line")
                    .key("trailing_para").wrap().w_full().font(TextStyle::new(13.0, 400.0)).color(WHITE)
                    .trailing_on_last_line(6.0, el().key("trail_badge").size(28.0, 14.0).fill(PANEL)),
            )
            .child(
                row().key("fit_row").w_full().h(120.0).gap(8.0)
                    .child(el().key("row_fit").aspect_fit(1.5).fill(ACCENT))
                    .child(text("Both text and aspect fit").key("text_and_fit").wrap().aspect_fit(2.0).fill(PANEL).color(WHITE)),
            )
            .child(el().key("trig").size(48.0, 22.0).fill(ACCENT));
        let popover = col().key("fit_pop").w(180.0).h(48.0).fill(WHITE)
            .child(text("Clamped popover copy").wrap().w_full().color(BG))
            .anchored_fit("trig", Side::Right, Align::Start, 4.0);
        el().w_full().h_full().child(row().w_full().h_full().child(side).child(main)).child(popover)
    }

    let (mut rt_idx, mut rt_full) = paired_runtimes(|| S { w: Live::new(140.0) }, view, (600.0, 420.0));
    rt_idx.frame(0.0);
    rt_full.frame(0.0);
    let commits0 = rt_idx.stats.commits;
    let (mut min_prose_h, mut max_prose_h) = (f32::INFINITY, 0.0_f32);
    let (mut min_fit_w, mut max_fit_w) = (f32::INFINITY, 0.0_f32);

    for step in (144..=360).step_by(4).chain((140..=356).rev().step_by(4)) {
        let w = step as f32;
        rt_idx.state.w.set(w);
        rt_full.state.w.set(w);
        rt_idx.frame(1.0 / 165.0);
        rt_full.frame(1.0 / 165.0);
        assert_eq!(rt_idx.stats.commits, commits0, "w={w}: 0 commits");
        assert_live_size_parity(&rt_idx, &rt_full, &format!("drag w={w}"));
        let (prose_h, fit_w) = (rect_of(&rt_idx, "prose")[3], rect_of(&rt_idx, "row_fit")[2]);
        (min_prose_h, max_prose_h) = (min_prose_h.min(prose_h), max_prose_h.max(prose_h));
        (min_fit_w, max_fit_w) = (min_fit_w.min(fit_w), max_fit_w.max(fit_w));
        if matches!(step, 160 | 240 | 320 | 360) {
            assert_eq!(render_cpu(&rt_idx, 600, 420), render_cpu(&rt_full, 600, 420), "w={w}: CPU pixels");
        }
    }
    assert!(max_prose_h - min_prose_h > 10.0, "expected prose to rewrap across drag: {min_prose_h}..{max_prose_h}");
    assert!(max_fit_w - min_fit_w > 10.0, "expected aspect_fit to refit across drag: {min_fit_w}..{max_fit_w}");
    let sc = &rt_idx.core().frame.live_size_scratch;
    assert!(
        !sc.text_nodes.is_empty() && !sc.aspect_fit_nodes.is_empty(),
        "static indices stay cached for unchanged nodes_gen"
    );
    assert!(
        sc.trailing_sizes.is_empty()
            && sc.rows.is_empty()
            && sc.resolved.is_empty()
            && sc.place.deferred.is_empty()
    );
    assert!(sc.retained_bytes() > 0);

    #[cfg(not(target_arch = "wasm32"))]
    rt_idx.core_mut().trim_unused();
    rt_idx.core_mut().rest();
    let sc = &rt_idx.core().frame.live_size_scratch;
    assert!(
        sc.prev.is_empty()
            && sc.text_nodes.is_empty()
            && sc.aspect_fit_nodes.is_empty()
            && sc.scroll_nodes.is_empty()
            && sc.trailing_nodes.is_empty()
    );
    assert!(
        sc.prev.capacity() <= 64
            && sc.text_nodes.capacity() <= 64
            && sc.aspect_fit_nodes.capacity() <= 16
            && sc.scroll_nodes.capacity() <= 16
            && sc.trailing_nodes.capacity() <= 16
    );
}

#[test]
fn live_size_indexed_matches_full_scan_with_exiting_nodes_and_membership_changes() {
    struct S { w: Live<f32>, show_exiting: bool, add_new: bool }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut main = col().key("main").grow(1.0).min_w(0.0).h_full().fill(BG).padding(8.0).gap(6.0)
            .child(text("Persistent paragraph that wraps while sibling exit animations run in the retired tail.").key("main_txt").wrap().w_full().color(WHITE))
            .child(col().w_full().h(64.0).child(el().key("main_fit").aspect_fit(1.5).fill(ACCENT)));
        if s.show_exiting {
            main = main
                .child(text("Exiting label").key("exit_txt").color(WHITE).transition(rune_motion::Transition::opacity()))
                .child(col().key("exit_fit_wrap").w_full().h(40.0).child(el().key("exit_fit").aspect_fit(2.0).fill(PANEL)).transition(rune_motion::Transition::opacity()));
        }
        if s.add_new {
            main = main
                .child(text("Freshly added wrapping label after membership change").key("added_txt").wrap().w_full().color(WHITE))
                .child(col().w_full().h(48.0).child(el().key("added_fit").aspect_fit(2.0).fill(ACCENT)));
        }
        row().w_full().h_full().child(el().key("side").w(140.0).h_full().live_width(&s.w).fill(PANEL)).child(main)
    }

    let (mut rt_idx, mut rt_full) = paired_runtimes(|| S { w: Live::new(140.0), show_exiting: true, add_new: false }, view, (520.0, 320.0));
    rt_idx.frame(0.0);
    rt_full.frame(0.0);
    rt_idx.update(|s, _| s.show_exiting = false);
    rt_full.update(|s, _| s.show_exiting = false);
    rt_idx.frame(1.0 / 60.0);
    rt_full.frame(1.0 / 60.0);
    assert!(rt_idx.core().tree.nodes.len() > rt_idx.core().commit.memo.present_len, "expected exiting tail");
    let commits_exit = rt_idx.stats.commits;

    for w in [170.0_f32, 220.0, 270.0, 310.0] {
        rt_idx.state.w.set(w);
        rt_full.state.w.set(w);
        rt_idx.frame(1.0 / 165.0);
        rt_full.frame(1.0 / 165.0);
        assert_eq!(rt_idx.stats.commits, commits_exit, "exit drag w={w}: 0 commits");
        let present_len = rt_idx.core().commit.memo.present_len;
        assert!(rt_idx.core().tree.nodes.len() > present_len, "exit tail stays active");
        for (i, n) in rt_idx.core().tree.nodes.iter().enumerate().skip(present_len) {
            assert_eq!(rt_idx.core().tree.node_index.get(&n.id).copied(), Some(i), "exit tail node indexed");
        }
        assert_live_size_parity(&rt_idx, &rt_full, &format!("during exit drag w={w}"));
    }

    for _ in 0..180 {
        rt_idx.frame(1.0 / 60.0);
        rt_full.frame(1.0 / 60.0);
        if rt_idx.core().tree.nodes.len() == rt_idx.core().commit.memo.present_len
            && rt_full.core().tree.nodes.len() == rt_full.core().commit.memo.present_len
        {
            break;
        }
    }
    assert_eq!(rt_idx.core().tree.nodes.len(), rt_idx.core().commit.memo.present_len);

    rt_idx.update(|s, _| s.add_new = true);
    rt_full.update(|s, _| s.add_new = true);
    rt_idx.frame(1.0 / 60.0);
    rt_full.frame(1.0 / 60.0);
    let commits_added = rt_idx.stats.commits;
    for w in [260.0_f32, 200.0, 150.0] {
        rt_idx.state.w.set(w);
        rt_full.state.w.set(w);
        rt_idx.frame(1.0 / 165.0);
        rt_full.frame(1.0 / 165.0);
        assert_eq!(rt_idx.stats.commits, commits_added, "post-add drag w={w}: 0 commits");
        assert_live_size_parity(&rt_idx, &rt_full, &format!("post-add drag w={w}"));
    }

    let commit_gen = rt_idx.core().commit.commit_gen();
    let present = &rt_idx.core().tree.nodes[..rt_idx.core().commit.memo.present_len];
    assert!(present.len() >= 3);
    let mut scratch = super::LiveSizeScratch::default();
    scratch.snapshot(present, rt_idx.core().geom(), commit_gen);
    assert!(scratch.can_use_indices(present, commit_gen));
    assert!(!scratch.can_use_indices(&present[..present.len() - 1], commit_gen));
    assert!(!scratch.can_use_indices(present, commit_gen.wrapping_add(1)));

    // Same-length replacement with different boundary node IDs must also reject cached indices.
    let head = &present[..present.len() - 1];
    let tail = &present[1..];
    assert_eq!(head.len(), tail.len());
    scratch.snapshot(head, rt_idx.core().geom(), commit_gen);
    assert!(scratch.can_use_indices(head, commit_gen));
    assert!(!scratch.can_use_indices(tail, commit_gen));

    // Subtree stamp must reject shifted subroot, commit_gen bumps, and same-length replacements.
    let sub = &present[1..present.len() - 1];
    let alt = &present[2..];
    assert_eq!(sub.len(), alt.len());
    scratch.snapshot_subtree(present, sub, rt_idx.core().geom(), 1, commit_gen);
    assert!(scratch.can_use_subtree_indices(sub, 1, commit_gen));
    assert!(!scratch.can_use_subtree_indices(sub, 2, commit_gen));
    assert!(!scratch.can_use_subtree_indices(sub, 1, commit_gen.wrapping_add(1)));
    assert!(!scratch.can_use_subtree_indices(alt, 1, commit_gen));
}

#[test]
fn live_size_indexed_matches_full_scan_across_font_epoch_retry() {
    struct S { w: Live<f32> }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let main = col().key("main").grow(1.0).min_w(0.0).h_full().fill(BG).padding(8.0).gap(6.0)
            .child(
                row().key("fit_row").w_full().h(64.0).gap(6.0)
                    .child(el().key("fit_only").aspect_fit(1.5).fill(ACCENT))
                    .child(text("字体修复issue fit+text").key("text_and_fit").wrap().aspect_fit(2.0).fill(PANEL).color(WHITE)),
            )
            .child(text("Font epoch retry parity: 字体修复issue 中文测试 wrapping across pane drag widths.").key("prose_cjk").wrap().w_full().font(TextStyle::new(14.0, 400.0)).color(WHITE))
            .child(text("Inline  target").key("inline_txt").w(180.0).wrap().color(WHITE).inline(7, InlineBox::new(18.0, 12.0), el().key("inline_box").fill(ACCENT)));
        row().w_full().h_full().child(el().key("side").w(140.0).h_full().live_width(&s.w).fill(PANEL)).child(main)
    }

    // Phase A: pre-layout stale text_epoch during an in-place live_width drag.
    let (mut rt_idx, mut rt_full) = paired_runtimes(|| S { w: Live::new(140.0) }, view, (520.0, 260.0));
    rt_idx.frame(0.0);
    rt_full.frame(0.0);
    let epoch0 = rt_idx.text.text_epoch();
    let ja = crate::text::Language::parse("ja").ok();
    assert!(rt_idx.core_mut().text.set_language(ja));
    assert!(rt_full.core_mut().text.set_language(ja));
    let epoch1 = rt_idx.text.text_epoch();
    assert_ne!(epoch1, epoch0);
    rt_idx.core_mut().commit.text_epoch = epoch1;
    rt_full.core_mut().commit.text_epoch = epoch1;
    let commits0 = rt_idx.stats.commits;
    for w in [180.0_f32, 240.0, 300.0] {
        rt_idx.state.w.set(w);
        rt_full.state.w.set(w);
        rt_idx.frame(1.0 / 165.0);
        rt_full.frame(1.0 / 165.0);
        assert_eq!(rt_idx.stats.commits, commits0, "stale-epoch drag w={w}: 0 commits");
        assert_live_size_parity(&rt_idx, &rt_full, &format!("stale-epoch drag w={w}"));
    }
    let idx_present = rt_idx.core().commit.memo.present_len;
    let present = &rt_idx.core().tree.nodes[..idx_present];
    for n in present {
        if n.has_text() {
            assert_eq!(n.text_epoch(), rt_idx.text.text_epoch(), "text node refreshed to current epoch");
        }
    }
    let mut sc = super::LiveSizeScratch::default();
    sc.snapshot(present, rt_idx.core().geom(), rt_idx.core().commit.commit_gen());
    let both_idx = present.iter().position(|n| n.key.as_deref() == Some("text_and_fit")).unwrap();
    assert!(sc.aspect_fit_nodes.contains(&both_idx) && sc.text_nodes.contains(&both_idx));

    // Phase B: mid-pass font-epoch bump DURING `live_size` must execute the retry merge
    // `reset_aspect_fit_and_mark_text_dirty` and re-lay out shared text + `aspect_fit` nodes.
    let epoch_before_retry = rt_idx.text.text_epoch();
    let commits_before_retry = rt_idx.stats.commits;
    let both_before = node_by_key(&rt_idx, "text_and_fit");
    let both_paint_before = both_before.epoch;
    let both_w_before = rt_idx.geom().w(both_before);
    let inline_paint_before = node_by_key(&rt_idx, "inline_txt").epoch;
    rt_idx.core_mut().frame.live_size_scratch.bump_epoch_once_in_relayout = true;
    rt_full.core_mut().frame.live_size_scratch.bump_epoch_once_in_relayout = true;
    rt_idx.state.w.set(160.0);
    rt_full.state.w.set(160.0);
    rt_idx.frame(1.0 / 165.0);
    rt_full.frame(1.0 / 165.0);
    assert_eq!(rt_idx.stats.commits, commits_before_retry, "mid-pass retry: 0 commits");
    assert!(
        rt_idx.text.text_epoch() > epoch_before_retry,
        "font epoch must advance during the live_size pass"
    );
    assert_eq!(
        rt_idx.core().frame.live_size_scratch.retry_merge_runs,
        1,
        "indexed live_size must execute reset_aspect_fit_and_mark_text_dirty retry"
    );
    assert_eq!(
        rt_full.core().frame.live_size_scratch.retry_merge_runs,
        1,
        "full-scan live_size must execute reset_aspect_fit_and_mark_text_dirty retry"
    );
    let both_after = node_by_key(&rt_idx, "text_and_fit");
    assert_eq!(
        both_after.text_epoch(),
        rt_idx.text.text_epoch(),
        "shared text+aspect_fit node must refresh text_epoch during retry"
    );
    assert_ne!(
        both_after.epoch, both_paint_before,
        "shared text+aspect_fit node must relayout and bump paint epoch during retry"
    );
    let both_after_local = rt_idx.node_local_of(both_after);
    assert!(
        both_after_local.w > both_w_before + 10.0,
        "shared text+aspect_fit node must refit to wider room after retry reset: {} -> {}",
        both_w_before,
        both_after_local.w
    );
    assert!(
        (both_after_local.w - both_after_local.h * 2.0).abs() < 1e-2,
        "shared text+aspect_fit node must preserve 2:1 aspect ratio after retry: {:?}",
        both_after_local
    );
    let inline_after = node_by_key(&rt_idx, "inline_txt");
    assert_eq!(
        inline_after.text_epoch(),
        rt_idx.text.text_epoch(),
        "fixed-width inline text node must refresh text_epoch during retry"
    );
    assert_ne!(
        inline_after.epoch, inline_paint_before,
        "fixed-width inline text node must bump paint epoch during retry"
    );
    for n in &rt_idx.core().tree.nodes[..rt_idx.core().commit.memo.present_len] {
        if n.has_text() {
            assert_eq!(n.text_epoch(), rt_idx.text.text_epoch(), "all present text nodes refreshed after retry");
        }
    }
    assert_live_size_parity(&rt_idx, &rt_full, "mid-pass font-epoch retry");
    assert_eq!(render_cpu(&rt_idx, 520, 260), render_cpu(&rt_full, 520, 260), "mid-pass retry: CPU pixels");

    // Subsequent drag without another epoch bump must not spuriously re-enter retry.
    rt_idx.state.w.set(240.0);
    rt_full.state.w.set(240.0);
    rt_idx.frame(1.0 / 165.0);
    rt_full.frame(1.0 / 165.0);
    assert_eq!(rt_idx.core().frame.live_size_scratch.retry_merge_runs, 1);
    assert_eq!(rt_full.core().frame.live_size_scratch.retry_merge_runs, 1);
    assert_live_size_parity(&rt_idx, &rt_full, "post-retry drag");

    // Directly verify the indexed merge resets fitted `aspect_fit` style on the shared
    // `text_and_fit` node identically to the full-tree fallback.
    let present_len = rt_idx.core().commit.memo.present_len;
    let both_taffy_idx = node_by_key(&rt_idx, "text_and_fit").taffy;
    let both_taffy_full = node_by_key(&rt_full, "text_and_fit").taffy;
    assert_eq!(rt_idx.core().commit.layout.style(both_taffy_idx).flex_grow(), 0.0);
    assert_eq!(rt_full.core().commit.layout.style(both_taffy_full).flex_grow(), 0.0);
    let mut sc_merge = super::LiveSizeScratch::default();
    sc_merge.snapshot(&rt_idx.core().tree.nodes[..present_len], rt_idx.core().geom(), rt_idx.core().commit.commit_gen());
    {
        let core = rt_idx.core_mut();
        super::reset_aspect_fit_and_mark_text_dirty(
            &mut core.commit.layout,
            &core.tree.nodes[..present_len],
            Some((sc_merge.aspect_fit_nodes.as_slice(), sc_merge.text_nodes.as_slice())),
        );
    }
    {
        let core = rt_full.core_mut();
        super::reset_aspect_fit_and_mark_text_dirty(
            &mut core.commit.layout,
            &core.tree.nodes[..present_len],
            None,
        );
    }
    assert_eq!(rt_idx.core().commit.layout.style(both_taffy_idx).flex_grow(), 1.0);
    assert_eq!(
        rt_idx.core().commit.layout.style(both_taffy_idx),
        rt_full.core().commit.layout.style(both_taffy_full),
        "indexed reset_aspect_fit_and_mark_text_dirty must match full-tree reset style on shared node"
    );

    // Phase C: mid-pass synchronous CJK fallback drag without spawning a racing async worker.
    struct SyncCjk {
        w: Live<f32>,
        prose: LiveText,
    }
    fn view_cjk(s: &SyncCjk, _: &mut Cx<SyncCjk>) -> El {
        let main = col().key("main").grow(1.0).min_w(0.0).h_full().fill(BG).padding(8.0).gap(6.0)
            .child(
                row().key("fit_row").w_full().h(64.0).gap(6.0)
                    .child(el().key("fit_only").aspect_fit(1.5).fill(ACCENT))
                    .child(text("fit+text").key("text_and_fit").wrap().aspect_fit(2.0).fill(PANEL).color(WHITE)),
            )
            .child(text("Latin placeholder").key("prose_cjk").live_text_reflow(&s.prose).wrap().w_full().font(TextStyle::new(14.0, 400.0)).color(WHITE))
            .child(text("Inline  target").key("inline_txt").w(180.0).wrap().color(WHITE).inline(7, InlineBox::new(18.0, 12.0), el().key("inline_box").fill(ACCENT)));
        row().w_full().h_full().child(el().key("side").w(140.0).h_full().live_width(&s.w).fill(PANEL)).child(main)
    }
    let (mut rt_idx2, mut rt_full2) = paired_runtimes(
        || SyncCjk { w: Live::new(140.0), prose: LiveText::new("Latin placeholder") },
        view_cjk,
        (520.0, 260.0),
    );
    rt_idx2.frame(0.0);
    rt_full2.frame(0.0);
    let commits2 = rt_idx2.stats.commits;
    rt_idx2.state.prose.set_instant("Font epoch retry parity: 字体修复issue 中文测试 wrapping across pane drag widths.");
    rt_full2.state.prose.set_instant("Font epoch retry parity: 字体修复issue 中文测试 wrapping across pane drag widths.");
    for w in [190.0_f32, 250.0, 310.0] {
        rt_idx2.state.w.set(w);
        rt_full2.state.w.set(w);
        rt_idx2.frame(1.0 / 165.0);
        rt_full2.frame(1.0 / 165.0);
        assert_eq!(rt_idx2.stats.commits, commits2, "sync-fallback drag w={w}: 0 commits");
        assert_live_size_parity(&rt_idx2, &rt_full2, &format!("sync-fallback drag w={w}"));
    }
}

#[test]
fn live_size_indexed_matches_full_scan_for_virtual_rows_growth_anchoring_and_window_commit() {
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
                                    text(format!("Timeline item {i}: detailed text that wraps cleanly as the divider narrows."))
                                        .wrap().w_full().font(TextStyle::new(13.0, 400.0)).color(WHITE),
                                )
                            },
                        ),
                    ),
            )
    }

    let (mut rt_idx, mut rt_full) = paired_runtimes(|| S { w: Live::new(120.0), h: Live::new(220.0) }, view, (560.0, 820.0));
    rt_idx.frame(0.0);
    rt_full.frame(0.0);
    while rt_idx.animating || rt_full.animating {
        rt_idx.frame(1.0 / 60.0);
        rt_full.frame(1.0 / 60.0);
    }
    rt_idx.update(|_, tx| tx.scroll_to_y("vp", 600.0));
    rt_full.update(|_, tx| tx.scroll_to_y("vp", 600.0));
    rt_idx.frame(1.0 / 60.0);
    rt_full.frame(1.0 / 60.0);
    while rt_idx.animating || rt_full.animating {
        rt_idx.frame(1.0 / 60.0);
        rt_full.frame(1.0 / 60.0);
    }
    let scroll_of = |rt: &Runtime<S>| {
        let s = rt.core().scroll_samples().into_iter().find(|p| p.path.ends_with("vp")).expect("vp");
        (s.offset_y, s.max_y, s.pinned)
    };

    for w in [160.0_f32, 210.0, 260.0, 300.0, 220.0, 140.0] {
        rt_idx.state.w.set(w);
        rt_full.state.w.set(w);
        rt_idx.frame(1.0 / 165.0);
        rt_full.frame(1.0 / 165.0);
        assert_live_size_parity(&rt_idx, &rt_full, &format!("virtual drag w={w}"));
        assert_eq!(scroll_of(&rt_idx), scroll_of(&rt_full), "virtual scroll w={w}");
    }

    let commits_before_grow = rt_idx.stats.commits;
    rt_idx.state.h.set(760.0);
    rt_full.state.h.set(760.0);
    rt_idx.frame(1.0 / 165.0);
    rt_full.frame(1.0 / 165.0);
    assert!(rt_idx.stats.commits > commits_before_grow, "crossing overscan must trigger virtual commit");
    assert_live_size_parity(&rt_idx, &rt_full, "virtual window commit");
    assert_eq!(scroll_of(&rt_idx), scroll_of(&rt_full), "virtual scroll after commit");

    for w in [180.0_f32, 240.0] {
        rt_idx.state.w.set(w);
        rt_full.state.w.set(w);
        rt_idx.frame(1.0 / 165.0);
        rt_full.frame(1.0 / 165.0);
        assert_live_size_parity(&rt_idx, &rt_full, &format!("post-remount drag w={w}"));
        assert_eq!(scroll_of(&rt_idx), scroll_of(&rt_full), "post-remount scroll w={w}");
    }
}

fn assert_bitwise_geometry_and_index<S: 'static>(
    rt_a: &Runtime<S>,
    rt_b: &Runtime<S>,
    label: &str,
) {
    let (ca, cb) = (rt_a.core(), rt_b.core());
    let pa = ca.commit.memo.present_len.min(ca.tree.nodes.len());
    let pb = cb.commit.memo.present_len.min(cb.tree.nodes.len());
    assert_eq!(pa, pb, "{label}: present_len");
    assert_eq!(ca.tree.nodes.len(), cb.tree.nodes.len(), "{label}: total nodes");
    for i in 0..pa {
        let (na, nb) = (&ca.tree.nodes[i], &cb.tree.nodes[i]);
        let (la, lb) = (ca.node_local_of(na), cb.node_local_of(nb));
        assert_eq!(
            [la.x.to_bits(), la.y.to_bits(), la.w.to_bits(), la.h.to_bits()],
            [lb.x.to_bits(), lb.y.to_bits(), lb.w.to_bits(), lb.h.to_bits()],
            "{label}: local bits at node {i} ({:?})",
            na.key
        );
        assert_eq!(
            ca.node_target(i).map(f32::to_bits),
            cb.node_target(i).map(f32::to_bits),
            "{label}: target bits at node {i} ({:?})",
            na.key
        );
        assert_eq!(
            ca.node_inset(na).map(f32::to_bits),
            cb.node_inset(nb).map(f32::to_bits),
            "{label}: inset bits at node {i} ({:?})",
            na.key
        );
    }
    assert_eq!(ca.tree.node_index.len(), ca.tree.nodes.len(), "{label}: a node_index len");
    assert_eq!(cb.tree.node_index.len(), cb.tree.nodes.len(), "{label}: b node_index len");
    for (i, n) in ca.tree.nodes.iter().enumerate() {
        assert_eq!(ca.tree.node_index.get(&n.id).copied(), Some(i), "{label}: a node_index[{i}]");
    }
    for (i, n) in cb.tree.nodes.iter().enumerate() {
        assert_eq!(cb.tree.node_index.get(&n.id).copied(), Some(i), "{label}: b node_index[{i}]");
    }
    assert_eq!(rt_a.instances.len(), rt_b.instances.len(), "{label}: instance len");
    for (k, (a, b)) in rt_a.instances.iter().zip(&rt_b.instances).enumerate() {
        assert_eq!(
            (a.rect.map(f32::to_bits), a.fill, a.clip, a.border, a.radii, a.params[1]),
            (b.rect.map(f32::to_bits), b.fill, b.clip, b.border, b.radii, b.params[1]),
            "{label}: instance {k}"
        );
    }
}

#[test]
fn live_width_spring_preserves_node_index_caches_indices_and_invalidates_on_nodes_gen() {
    struct S {
        open: bool,
        show_overlay: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let target_w = if s.open { 200.0 } else { 120.0 };
        let side = col()
            .key("side")
            .h_full()
            .fill(PANEL)
            .padding(6.0)
            .gap(4.0)
            .animated_width(target_w, crate::Spring::new(0.2, 0.0))
            .child(text("Sidebar header").key("side_lbl").font(TextStyle::new(13.0, 500.0)).color(WHITE));
        let main = col()
            .key("main")
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .fill(BG)
            .padding(8.0)
            .gap(6.0)
            .child(
                text("Static fixed-width label that stays unchanged across spring ticks.")
                    .key("fixed_txt")
                    .w(180.0)
                    .wrap()
                    .font(TextStyle::new(12.0, 400.0))
                    .color(WHITE),
            )
            .child(
                text("Responsive paragraph that wraps cleanly as the sidebar spring advances.")
                    .key("wrap_txt")
                    .wrap()
                    .w_full()
                    .font(TextStyle::new(13.0, 400.0))
                    .color(WHITE),
            )
            .child(
                row()
                    .key("rtl_row")
                    .w_full()
                    .h(20.0)
                    .gap(6.0)
                    .dir(crate::Direction::Rtl)
                    .child(el().key("rtl_a").size(40.0, 16.0).fill(ACCENT))
                    .child(text("RTL").key("rtl_b").color(WHITE)),
            )
            .child(el().key("trig").size(48.0, 20.0).fill(ACCENT))
            .child(
                col()
                    .key("vp")
                    .w_full()
                    .h(180.0)
                    .scroll(ScrollSpec { stick_bottom: true })
                    .child(
                        col().key("vlist").w_full().gap(4.0).growth(GrowthSpec::default()).virtual_rows(
                            24,
                            30.0,
                            |_: &S, i| format!("row_{i}").into(),
                            |_: &S, i| {
                                col().w_full().padding(4.0).fill(PANEL).child(
                                    text(format!("Row {i}: spring parity entry"))
                                        .wrap()
                                        .w_full()
                                        .font(TextStyle::new(12.0, 400.0))
                                        .color(WHITE),
                                )
                            },
                        ),
                    ),
            );
        let mut root = el()
            .w_full()
            .h_full()
            .child(row().w_full().h_full().child(side).child(main));
        if s.show_overlay {
            root = root.child(
                col()
                    .key("fit_pop")
                    .w(240.0)
                    .h(44.0)
                    .fill(WHITE)
                    .child(text("Clamped overlay").color(BG))
                    .anchored_fit("trig", Side::Right, Align::Start, 4.0),
            );
        }
        root
    }

    let (mut rt_idx, mut rt_full) = paired_runtimes(
        || S { open: false, show_overlay: false },
        view,
        (720.0, 420.0),
    );
    rt_idx.set_system_reduced_motion(false);
    rt_full.set_system_reduced_motion(false);
    rt_idx.frame(0.0);
    rt_full.frame(0.0);
    while rt_idx.animating || rt_full.animating {
        rt_idx.frame(1.0 / 60.0);
        rt_full.frame(1.0 / 60.0);
    }

    rt_idx.update(|s, tx| {
        s.open = true;
        tx.animated();
    });
    rt_full.update(|s, tx| {
        s.open = true;
        tx.animated();
    });
    rt_idx.frame(1.0 / 165.0);
    rt_full.frame(1.0 / 165.0);

    let nodes_gen0 = rt_idx.core().tree.nodes_gen();
    let commits0 = rt_idx.stats.commits;
    let rebuilds0 = rt_idx.core().tree.node_index.rebuilds();
    let mut same_gen_ticks = 0usize;
    for tick in 0..16 {
        rt_idx.frame(1.0 / 165.0);
        rt_full.frame(1.0 / 165.0);
        assert_live_size_parity(&rt_idx, &rt_full, &format!("spring tick {tick}"));
        assert_bitwise_geometry_and_index(&rt_idx, &rt_full, &format!("spring tick {tick}"));
        if rt_idx.core().tree.nodes_gen() == nodes_gen0 && rt_idx.stats.commits == commits0 {
            same_gen_ticks += 1;
            assert_eq!(
                rt_idx.core().tree.node_index.rebuilds(),
                rebuilds0,
                "tick {tick}: node_index must not rebuild on same-gen live_width spring"
            );
        }
    }
    assert!(same_gen_ticks >= 6, "expected >= 6 zero-commit spring ticks, got {same_gen_ticks}");
    {
        let core = rt_idx.core();
        assert!(core.tree.node_index.is_synced_len(core.tree.nodes.len()));
        assert!(!core.frame.live_size_scratch.has_fit_above);
        assert_eq!(core.frame.live_size_scratch.scroll_nodes.len(), 1);
        assert!(core.frame.live_size_scratch.index_builds >= 1);
        assert!(core.frame.live_size_scratch.index_hits >= 1);
        assert!(core.frame.live_size_scratch.prev_reuses >= 1);
    }

    // Commit adds an `above.fit` overlay: `nodes_gen` changes and cached indices must rebuild.
    let builds_before = rt_idx.core().frame.live_size_scratch.index_builds;
    rt_idx.update(|s, tx| {
        s.show_overlay = true;
        s.open = false;
        tx.animated();
    });
    rt_full.update(|s, tx| {
        s.show_overlay = true;
        s.open = false;
        tx.animated();
    });
    rt_idx.frame(1.0 / 165.0);
    rt_full.frame(1.0 / 165.0);
    assert_ne!(rt_idx.core().tree.nodes_gen(), nodes_gen0, "commit must bump nodes_gen");
    let nodes_gen1 = rt_idx.core().tree.nodes_gen();
    let rebuilds1 = rt_idx.core().tree.node_index.rebuilds();
    for tick in 0..8 {
        rt_idx.frame(1.0 / 165.0);
        rt_full.frame(1.0 / 165.0);
        assert_live_size_parity(&rt_idx, &rt_full, &format!("overlay spring tick {tick}"));
        assert_bitwise_geometry_and_index(&rt_idx, &rt_full, &format!("overlay spring tick {tick}"));
        if rt_idx.core().tree.nodes_gen() == nodes_gen1 {
            assert_eq!(rt_idx.core().tree.node_index.rebuilds(), rebuilds1);
        }
    }
    let sc = &rt_idx.core().frame.live_size_scratch;
    assert!(sc.index_builds > builds_before, "nodes_gen change must invalidate cached indices");
    assert!(sc.has_fit_above, "cached has_fit_above must detect added anchored_fit overlay");
}

#[test]
fn live_width_cached_ticks_match_fresh_runtime_and_truncated_inline_chip() {
    struct S {
        init: f32,
        w: Live<f32>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let side = el().key("side").w(s.init).h_full().live_width(&s.w).fill(PANEL);
        let main = col()
            .key("main")
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .fill(BG)
            .padding(8.0)
            .gap(6.0)
            .child(
                text("Long truncated prefix  with inline chip hidden when narrow and shown when wide")
                    .key("trunc_inline")
                    .truncate()
                    .w_full()
                    .font(TextStyle::new(13.0, 400.0))
                    .color(WHITE)
                    .inline(
                        22,
                        InlineBox::new(28.0, 14.0),
                        row()
                            .key("chip")
                            .fill(ACCENT)
                            .child(text("OK").key("chip_txt").font(TextStyle::new(10.0, 600.0)).color(BG)),
                    ),
            )
            .child(
                row()
                    .key("rtl_bar")
                    .w_full()
                    .h(22.0)
                    .gap(4.0)
                    .dir(crate::Direction::Rtl)
                    .child(el().key("r1").size(24.0, 14.0).fill(ACCENT))
                    .child(el().key("r2").size(32.0, 14.0).fill(PANEL)),
            )
            .child(el().key("trig").size(40.0, 20.0).fill(ACCENT));
        let pop = col()
            .key("pop")
            .w(180.0)
            .h(36.0)
            .fill(WHITE)
            .anchored_fit("trig", Side::Right, Align::Start, 4.0);
        el().w_full().h_full().child(row().w_full().h_full().child(side).child(main)).child(pop)
    }

    let (mut rt_idx, mut rt_full) =
        paired_runtimes(|| S { init: 120.0, w: Live::new(120.0) }, view, (520.0, 220.0));
    rt_idx.frame(0.0);
    rt_full.frame(0.0);
    let commits0 = rt_idx.stats.commits;
    let nodes_gen0 = rt_idx.core().tree.nodes_gen();
    let rebuilds0 = rt_idx.core().tree.node_index.rebuilds();

    for w in [420.0_f32, 120.0, 380.0, 240.0] {
        rt_idx.state.w.set(w);
        rt_full.state.w.set(w);
        rt_idx.frame(1.0 / 165.0);
        rt_full.frame(1.0 / 165.0);
        assert_eq!(rt_idx.stats.commits, commits0, "w={w}: 0 commits");
        assert_eq!(rt_idx.core().tree.nodes_gen(), nodes_gen0, "w={w}: same nodes_gen");
        assert_eq!(rt_idx.core().tree.node_index.rebuilds(), rebuilds0, "w={w}: 0 node_index rebuilds");
        assert_live_size_parity(&rt_idx, &rt_full, &format!("trunc inline w={w}"));
        assert_bitwise_geometry_and_index(&rt_idx, &rt_full, &format!("trunc inline w={w}"));
    }

    // Compare settled cached runtime against a freshly constructed runtime at the exact final width.
    let mut rt_fresh = Runtime::new(
        S { init: 240.0, w: Live::new(240.0) },
        view,
        (520.0, 220.0),
        Env::new(true, 1.0),
    );
    rt_fresh.check_live_only(false);
    rt_fresh.frame(0.0);
    assert_live_size_parity(&rt_idx, &rt_fresh, "cached vs fresh at w=240");
    assert_bitwise_geometry_and_index(&rt_idx, &rt_fresh, "cached vs fresh at w=240");

    // Verify `can_use_indices_for_gen` rejects bumped `nodes_gen` and `end_pass(false, ..)` clears.
    let core = rt_idx.core();
    let present = &core.tree.nodes[..core.commit.memo.present_len];
    let cg = core.commit.commit_gen();
    let ng = core.tree.nodes_gen();
    assert!(core.frame.live_size_scratch.can_use_indices_for_gen(present, cg, ng));
    assert!(!core.frame.live_size_scratch.can_use_indices_for_gen(present, cg, ng.wrapping_add(1)));
    rt_idx.core_mut().frame.live_size_scratch.end_pass(false, false, 0, false, false, 0);
    assert!(rt_idx.core().frame.live_size_scratch.text_nodes.is_empty());
}

#[test]
fn eager_scroll_cull_mutation_gen_gates_live_size_prev_reuse() {
    struct S {
        w: Live<f32>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let rows = (0..96).map(|i| {
            row()
                .key(format!("row-{i}"))
                .w_full()
                .h(32.0)
                .shrink_by(0.0)
                .px(8.0)
                .fill(PANEL)
                .child(
                    text(format!("Item {i}"))
                        .key(format!("txt-{i}"))
                        .font(TextStyle::new(12.0, 400.0))
                        .color(WHITE),
                )
        });
        let side = el().key("side").w(120.0).h_full().live_width(&s.w).fill(PANEL);
        let vp = col()
            .key("vp")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children(rows);
        row().w_full().h_full().fill(BG).child(side).child(col().grow(1.0).min_w(0.0).h_full().child(vp))
    }

    let (mut rt_idx, mut rt_full) = paired_runtimes(|| S { w: Live::new(120.0) }, view, (640.0, 320.0));
    rt_idx.frame(0.0);
    rt_full.frame(0.0);
    assert!(!rt_idx.core().commit.eager_scroll_cull.is_empty());
    assert!(node_by_key(&rt_idx, "txt-25").deferred_offscreen());

    // No-op reads, no-op materialize/prune, and empty-to-empty `set` keep `mutation_gen` steady.
    let g0 = rt_idx.core().commit.eager_scroll_cull.mutation_gen();
    assert!(g0 >= 1);
    assert_eq!(rt_idx.core().commit.eager_scroll_cull.viewports().len(), 1);
    assert!(!rt_idx.core().commit.eager_scroll_cull.has_incomplete_overscan());
    assert!(!rt_idx.core_mut().materialize_eager_scroll_culls());
    rt_idx.core_mut().commit.eager_scroll_cull.shrink();
    assert_eq!(rt_idx.core().commit.eager_scroll_cull.mutation_gen(), g0);

    let mut cull = rune_runtime::runtime::commit::eager_scroll_cull::EagerScrollCullState::default();
    assert_eq!(cull.mutation_gen(), 0);
    assert!(cull.viewports_mut().is_empty());
    cull.set(Vec::new());
    assert_eq!(cull.mutation_gen(), 0);
    cull.set(rt_idx.core().commit.eager_scroll_cull.viewports().to_vec());
    assert_eq!(cull.mutation_gen(), 1);
    {
        let core = rt_idx.core();
        let present = core.commit.memo.present_len.min(core.tree.nodes.len());
        cull.prune_for_nodes(&core.tree.node_index, &core.tree.nodes, present);
        assert_eq!(cull.mutation_gen(), 1);
        cull.prune_for_nodes(&core.tree.node_index, &core.tree.nodes, 0);
        assert_eq!(cull.mutation_gen(), 2);
        cull.prune_for_nodes(&core.tree.node_index, &core.tree.nodes, 0);
        assert_eq!(cull.mutation_gen(), 2);
    }
    cull.set(rt_idx.core().commit.eager_scroll_cull.viewports().to_vec());
    assert_eq!(cull.mutation_gen(), 3);
    assert_eq!(cull.viewports_mut().len(), 1);
    assert_eq!(cull.mutation_gen(), 4);
    cull.set(Vec::new());
    assert_eq!(cull.mutation_gen(), 5);
    cull.set(Vec::new());
    assert_eq!(cull.mutation_gen(), 5);

    // Non-empty, unchanged `eager_scroll_cull` allows `prev` reuse on subsequent `live_size` ticks.
    let commits0 = rt_idx.stats.commits;
    let step = |rt_idx: &mut Runtime<S>, rt_full: &mut Runtime<S>, w: f32, label: &str| {
        rt_idx.state.w.set(w);
        rt_full.state.w.set(w);
        rt_idx.frame(1.0 / 60.0);
        rt_full.frame(1.0 / 60.0);
        assert_eq!(rt_idx.stats.commits, commits0, "{label}: 0 commits");
        assert_live_size_parity(rt_idx, rt_full, label);
        assert_bitwise_geometry_and_index(rt_idx, rt_full, label);
    };
    step(&mut rt_idx, &mut rt_full, 180.0, "culled seed tick");
    assert_eq!(rt_idx.core().frame.live_size_scratch.prev_reuses, 0);
    step(&mut rt_idx, &mut rt_full, 240.0, "culled reuse tick 1");
    assert_eq!(rt_idx.core().frame.live_size_scratch.prev_reuses, 1);
    step(&mut rt_idx, &mut rt_full, 200.0, "culled reuse tick 2");
    assert_eq!(rt_idx.core().frame.live_size_scratch.prev_reuses, 2);
    assert_eq!(rt_idx.core().commit.eager_scroll_cull.mutation_gen(), g0);

    // Materializing a deferred row inside the retention band invalidates one tick, then recovers.
    rt_idx.core_mut().materialize_deferred_for_reveal(None, "row-25", None);
    rt_full.core_mut().materialize_deferred_for_reveal(None, "row-25", None);
    assert!(!node_by_key(&rt_idx, "txt-25").deferred_offscreen());
    let g1 = rt_idx.core().commit.eager_scroll_cull.mutation_gen();
    assert!(g1 > g0);
    rt_idx.core_mut().materialize_deferred_for_reveal(None, "row-25", None);
    assert_eq!(rt_idx.core().commit.eager_scroll_cull.mutation_gen(), g1);

    step(&mut rt_idx, &mut rt_full, 160.0, "culled invalidation tick");
    assert_eq!(rt_idx.core().frame.live_size_scratch.prev_reuses, 2);
    assert_eq!(rt_idx.core().commit.eager_scroll_cull.mutation_gen(), g1);
    step(&mut rt_idx, &mut rt_full, 220.0, "culled recovery tick");
    assert_eq!(rt_idx.core().frame.live_size_scratch.prev_reuses, 3);

    // Clearing all remaining culled viewports bumps once and stays steady when already empty.
    rt_idx.core_mut().materialize_all_eager_scroll_culls();
    assert!(rt_idx.core().commit.eager_scroll_cull.is_empty());
    let g2 = rt_idx.core().commit.eager_scroll_cull.mutation_gen();
    assert!(g2 > g1);
    rt_idx.core_mut().materialize_all_eager_scroll_culls();
    assert_eq!(rt_idx.core().commit.eager_scroll_cull.mutation_gen(), g2);
}
