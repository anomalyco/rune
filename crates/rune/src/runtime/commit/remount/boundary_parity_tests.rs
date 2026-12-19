//! Bit-exact reference-mode parity tests for eligible fixed-scrollport `CommitKind::Remount`
//! `LayoutBoundary` commits across in-flow & out-of-flow scrollports, fractional DPIs, RTL,
//! exterior inputs, and bottom-pinned scroll notifications.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::el::{GrowthSpec, col, el, row, text, text_input};
use crate::runtime::Runtime;
use crate::runtime::commit::text_layout;
use crate::{Color, Cx, Direction, El, Env, Pick, ScrollSpec, TextEdit, TextStyle};

pub(super) const DT: f64 = 1.0 / 120.0;

#[inline]
fn rect_bits(r: rune_motion::Rect) -> [u32; 4] {
    [r.x.to_bits(), r.y.to_bits(), r.w.to_bits(), r.h.to_bits()]
}

#[inline]
fn box_bits(b: rune_layout::BoxLayout) -> ([u32; 4], [u32; 4]) {
    (
        [b.x.to_bits(), b.y.to_bits(), b.w.to_bits(), b.h.to_bits()],
        b.inset.map(f32::to_bits),
    )
}

fn visible_elements_bits<S: 'static>(
    rt: &Runtime<S>,
) -> Vec<(String, [u32; 4], [u32; 4], Option<String>)> {
    let mut out: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| e.visible[2] > 0.0 && e.visible[3] > 0.0 && !e.virtual_extent)
        .map(|e| {
            (
                e.path,
                e.rect.map(f32::to_bits),
                e.visible.map(f32::to_bits),
                e.text,
            )
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

pub(super) fn assert_bit_exact_parity<S: 'static>(
    rt_cand: &Runtime<S>,
    rt_ref: &Runtime<S>,
    viewport: (f32, f32),
    scale: f32,
    label: &str,
) {
    let cand_core = rt_cand.core();
    let ref_core = rt_ref.core();
    let cand_nodes = &cand_core.tree.nodes;
    let ref_nodes = &ref_core.tree.nodes;
    assert_eq!(
        cand_nodes.len(),
        ref_nodes.len(),
        "{label}: node count mismatch"
    );

    for (i, (a, b)) in cand_nodes.iter().zip(ref_nodes.iter()).enumerate() {
        let p = a.path.as_str();
        assert_eq!(p, b.path.as_str(), "{label}: path mismatch at node {i}");
        assert_eq!(a.key, b.key, "{label}: key mismatch at node {i} ({p:?})");
        assert_eq!(
            a.parent(),
            b.parent(),
            "{label}: parent mismatch at node {i} ({p:?})"
        );
        assert_eq!(
            (a.hidden(), a.inert(), a.flow(), a.pin()),
            (b.hidden(), b.inert(), b.flow(), b.pin()),
            "{label}: flags mismatch at node {i} ({p:?})"
        );
        assert_eq!(
            rect_bits(cand_core.node_local(i)),
            rect_bits(ref_core.node_local(i)),
            "{label}: local mismatch at {i} ({p:?})"
        );
        assert_eq!(
            cand_core.node_target(i).map(f32::to_bits),
            ref_core.node_target(i).map(f32::to_bits),
            "{label}: target mismatch at {i} ({p:?})"
        );
        assert_eq!(
            cand_core.node_inset(a).map(f32::to_bits),
            ref_core.node_inset(b).map(f32::to_bits),
            "{label}: inset mismatch at {i} ({p:?})"
        );
        assert_eq!(
            box_bits(cand_core.commit.layout.box_layout(a.taffy)),
            box_bits(ref_core.commit.layout.box_layout(b.taffy)),
            "{label}: taffy box_layout mismatch at {i} ({p:?})"
        );
        assert_eq!(
            cand_core
                .commit
                .layout
                .first_baseline(a.taffy)
                .map(f32::to_bits),
            ref_core
                .commit
                .layout
                .first_baseline(b.taffy)
                .map(f32::to_bits),
            "{label}: taffy first_baseline mismatch at {i} ({p:?})"
        );
        assert_eq!(
            a.text_layout().is_some(),
            b.text_layout().is_some(),
            "{label}: text_layout presence at {i}"
        );
        if let (Some(la), Some(lb), Some(sa), Some(sb)) = (
            a.text_layout(),
            b.text_layout(),
            a.text_spec(),
            b.text_spec(),
        ) {
            assert_eq!(
                (
                    a.text_epoch(),
                    a.elided.is_some(),
                    a.text_cut(cand_core.geom(), scale)
                ),
                (
                    b.text_epoch(),
                    b.elided.is_some(),
                    b.text_cut(ref_core.geom(), scale)
                ),
                "{label}: text state mismatch at {i} ({p:?})"
            );
            let (va, vb) = (la.view(), lb.view());
            assert_eq!(
                (
                    va.full_width().to_bits(),
                    va.width().to_bits(),
                    va.first_baseline().map(f32::to_bits)
                ),
                (
                    vb.full_width().to_bits(),
                    vb.width().to_bits(),
                    vb.first_baseline().map(f32::to_bits)
                ),
                "{label}: text metrics mismatch at {i} ({p:?})"
            );
            let (ea, oa) = text_layout::text_extent(
                cand_core.node_inset(a),
                sa,
                va,
                { let (w, h) = cand_core.node_size(a); let [x, y] = cand_core.node_origin(i); [x, y, w, h] },
                scale,
            );
            let (eb, ob) = text_layout::text_extent(
                ref_core.node_inset(b),
                sb,
                vb,
                { let (w, h) = ref_core.node_size(b); let [x, y] = ref_core.node_origin(i); [x, y, w, h] },
                scale,
            );
            assert_eq!(
                (rect_bits(ea), oa.map(f32::to_bits)),
                (rect_bits(eb), ob.map(f32::to_bits)),
                "{label}: text_extent at {i}"
            );
        }
    }

    let cand_base = cand_core.presented_baselines_by_path();
    let ref_base = ref_core.presented_baselines_by_path();
    assert_eq!(
        cand_base.len(),
        ref_base.len(),
        "{label}: presented_baselines count"
    );
    for (path, &ba) in &cand_base {
        assert_eq!(
            ba.to_bits(),
            ref_base[path].to_bits(),
            "{label}: baseline mismatch at {path:?}"
        );
    }

    assert_eq!(
        cand_core.commit.virtuals.len(),
        ref_core.commit.virtuals.len(),
        "{label}: virtuals len"
    );
    for (path, va) in &cand_core.commit.virtuals {
        let vb = &ref_core.commit.virtuals[path];
        assert_eq!(
            (&va.range, &va.shown),
            (&vb.range, &vb.shown),
            "{label}: virtual window at {path:?}"
        );
        assert_eq!(
            (
                va.viewport.to_bits(),
                va.top.to_bits(),
                va.tail.to_bits(),
                va.pad_start().to_bits(),
                va.pad_end().to_bits(),
                va.taffy_before().to_bits(),
                va.taffy_after().to_bits(),
            ),
            (
                vb.viewport.to_bits(),
                vb.top.to_bits(),
                vb.tail.to_bits(),
                vb.pad_start().to_bits(),
                vb.pad_end().to_bits(),
                vb.taffy_before().to_bits(),
                vb.taffy_after().to_bits(),
            ),
            "{label}: virtual padding/extents at {path:?}"
        );
        assert_eq!(
            (va.max_offset().to_bits(), va.anchor_delta().to_bits()),
            (vb.max_offset().to_bits(), vb.anchor_delta().to_bits()),
            "{label}: virtual max_offset/anchor_delta at {path:?}"
        );
        let sa = &cand_core.scroll.scrolls[&cand_core.tree.path_ids[va.scroll_path.as_str()]];
        let sb = &ref_core.scroll.scrolls[&ref_core.tree.path_ids[vb.scroll_path.as_str()]];
        assert_eq!(
            (
                sa.offset.to_bits(),
                sa.max.to_bits(),
                sa.x.offset.to_bits(),
                sa.x.max.to_bits(),
                sa.pinned()
            ),
            (
                sb.offset.to_bits(),
                sb.max.to_bits(),
                sb.x.offset.to_bits(),
                sb.x.max.to_bits(),
                sb.pinned()
            ),
            "{label}: ScrollState mismatch at {:?}",
            va.scroll_path
        );
    }

    let (cand_els, ref_els) = (rt_cand.elements(), rt_ref.elements());
    assert_eq!(cand_els.len(), ref_els.len(), "{label}: ElementInfo len");
    for (i, (a, b)) in cand_els.iter().zip(&ref_els).enumerate() {
        assert_eq!(
            (
                &a.path,
                &a.key,
                a.role,
                &a.label,
                &a.text,
                a.text_cut,
                a.focusable,
                a.focused
            ),
            (
                &b.path,
                &b.key,
                b.role,
                &b.label,
                &b.text,
                b.text_cut,
                b.focusable,
                b.focused
            ),
            "{label}: ElementInfo semantics at {i}"
        );
        assert_eq!(
            (
                a.rect.map(f32::to_bits),
                a.target.map(f32::to_bits),
                a.visible.map(f32::to_bits),
                a.inset.map(f32::to_bits)
            ),
            (
                b.rect.map(f32::to_bits),
                b.target.map(f32::to_bits),
                b.visible.map(f32::to_bits),
                b.inset.map(f32::to_bits)
            ),
            "{label}: ElementInfo geometry at {i} ({:?})",
            a.path
        );
        assert_eq!(
            a.text_size.map(|s| s.map(f32::to_bits)),
            b.text_size.map(|s| s.map(f32::to_bits)),
            "{label}: ElementInfo text_size at {i}"
        );
    }

    let (cand_inst, ref_inst) = (&cand_core.instances, &ref_core.instances);
    assert_eq!(
        cand_inst.len(),
        ref_inst.len(),
        "{label}: painted Instance count"
    );
    for (i, (ia, ib)) in cand_inst.iter().zip(ref_inst).enumerate() {
        assert_eq!(
            (
                ia.rect.map(f32::to_bits),
                ia.clip.map(f32::to_bits),
                ia.radii.map(f32::to_bits),
                ia.fill.map(f32::to_bits),
                ia.border.map(f32::to_bits),
                [
                    ia.params[0].to_bits(),
                    ia.params[1].to_bits(),
                    ia.params[2].to_bits()
                ],
                ia.fade,
            ),
            (
                ib.rect.map(f32::to_bits),
                ib.clip.map(f32::to_bits),
                ib.radii.map(f32::to_bits),
                ib.fill.map(f32::to_bits),
                ib.border.map(f32::to_bits),
                [
                    ib.params[0].to_bits(),
                    ib.params[1].to_bits(),
                    ib.params[2].to_bits()
                ],
                ib.fade,
            ),
            "{label}: GPU instance {i} mismatch"
        );
    }

    let interactive = Pick::new().interactive(true);
    for gx in 0..=8 {
        let x = (viewport.0 * (gx as f32 + 0.5) / 9.0).clamp(1.0, viewport.0 - 1.0);
        for gy in 0..=8 {
            let y = (viewport.1 * (gy as f32 + 0.5) / 9.0).clamp(1.0, viewport.1 - 1.0);
            for (ha, hb) in [
                (rt_cand.element_at(x, y), rt_ref.element_at(x, y)),
                (
                    rt_cand.element_at_with(x, y, interactive),
                    rt_ref.element_at_with(x, y, interactive),
                ),
            ] {
                assert_eq!(
                    ha.as_ref()
                        .map(|p| (p.path(), p.key(), p.rect().map(f32::to_bits))),
                    hb.as_ref()
                        .map(|p| (p.path(), p.key(), p.rect().map(f32::to_bits))),
                    "{label}: hit-test mismatch at ({x}, {y})"
                );
            }
        }
    }
}

#[derive(Clone, Copy)]
enum MountMode {
    InFlowWithHeaderAndSidebar,
    PinnedOutOfFlow,
}

struct WorkspaceApp {
    mode: MountMode,
    rtl: bool,
    composer: TextEdit,
    views: Cell<u32>,
    at_bottom_log: Rc<RefCell<Vec<bool>>>,
    far_log: Rc<RefCell<Vec<bool>>>,
    clicks: Cell<u32>,
}

fn workspace_view(s: &WorkspaceApp, _: &mut Cx<WorkspaceApp>) -> El {
    let _ = crate::memo::layout_with("timeline-rows", |rect| (rect[2] / 8.0) as u32);
    s.views.set(s.views.get() + 1);
    let header = row()
        .key("header")
        .size(900.0, 44.0)
        .padding(8.0)
        .gap(12.0)
        .child(
            text("Workspace Session")
                .key("hdr-title")
                .font(TextStyle::new(15.0, 600.0))
                .color(Color::WHITE),
        )
        .child(
            el().key("hdr-pill")
                .size(72.0, 22.0)
                .fill(Color::WHITE)
                .on_press(|a: &mut WorkspaceApp| a.clicks.set(a.clicks.get() + 1)),
        );

    let mut sidebar = col()
        .key("sidebar")
        .size(200.0, 508.0)
        .padding(6.0)
        .gap(2.0);
    for i in 0..220 {
        sidebar = sidebar.child(
            row()
                .key(format!("nav-{i}"))
                .size(188.0, 18.0)
                .gap(4.0)
                .on_press(|a: &mut WorkspaceApp| a.clicks.set(a.clicks.get() + 1))
                .child(
                    el().key(format!("nav-dot-{i}"))
                        .size(8.0, 8.0)
                        .fill(Color::WHITE),
                )
                .child(
                    text(format!("Tab {i}"))
                        .key(format!("nav-lbl-{i}"))
                        .font(TextStyle::new(12.0, 400.0))
                        .color(Color::WHITE),
                ),
        );
    }

    let mut inspector = col()
        .key("inspector")
        .size(180.0, 508.0)
        .padding(6.0)
        .gap(2.0);
    for i in 0..180 {
        inspector = inspector.child(
            row().key(format!("ins-{i}")).size(168.0, 16.0).child(
                text(format!("Metric {i}: ok"))
                    .key(format!("ins-txt-{i}"))
                    .font(TextStyle::new(11.0, 400.0))
                    .color(Color::WHITE),
            ),
        );
    }

    let footer = row()
        .key("footer")
        .size(900.0, 48.0)
        .padding(8.0)
        .gap(10.0)
        .child(
            text_input(&s.composer, TextStyle::new(13.0, 400.0))
                .key("composer")
                .single_line()
                .size(640.0, 32.0)
                .on_edit(|a: &mut WorkspaceApp| &mut a.composer),
        )
        .child(
            text("Ready")
                .key("status-lbl")
                .font(TextStyle::new(12.0, 500.0))
                .color(Color::WHITE),
        );

    let list = col()
        .key("timeline-rows")
        .w_full()
        .gap(4.0)
        .growth(GrowthSpec::default())
        .virtual_rows(
            600,
            34.0,
            |_: &WorkspaceApp, i| Cow::Owned(format!("msg-{i}")),
            |_: &WorkspaceApp, i| {
                let extra = match i % 4 {
                    0 => "short summary line",
                    1 => "wrapped multi-clause diagnostic transcript row verifying variable row height measurement and scroll max clamping across virtual window shifts",
                    2 => "medium status check with action target",
                    _ => "compact entry",
                };
                row()
                    .w_full()
                    .padding(6.0)
                    .gap(8.0)
                    .on_press(|a: &mut WorkspaceApp| a.clicks.set(a.clicks.get() + 1))
                    .child(el().key("avatar").size(18.0, 18.0).fill(Color::WHITE))
                    .child(
                        col().w(440.0).gap(2.0).child(
                            text(format!("Row #{i}: {extra}"))
                                .key("body")
                                .font(TextStyle::new(13.0, 400.0))
                                .color(Color::WHITE)
                                .wrap(),
                        ),
                    )
            },
        );

    let (at_log, far_log) = (Rc::clone(&s.at_bottom_log), Rc::clone(&s.far_log));
    let mut scrollport = col()
        .key("timeline-vp")
        .size(520.0, 508.0)
        .padding(6.0)
        .border(1.0, Color::WHITE)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .on_at_bottom_if(move |_: &mut WorkspaceApp, at| {
            at_log.borrow_mut().push(at);
            false
        })
        .on_far_from_bottom_if(80.0, None, move |_: &mut WorkspaceApp, far| {
            far_log.borrow_mut().push(far);
            false
        })
        .child(list);
    if s.rtl {
        scrollport = scrollport.dir(Direction::Rtl);
    }

    let mut root = match s.mode {
        MountMode::InFlowWithHeaderAndSidebar => col()
            .key("root")
            .size(900.0, 600.0)
            .child(header)
            .child(
                row()
                    .key("body-band")
                    .size(900.0, 508.0)
                    .children([sidebar, scrollport, inspector]),
            )
            .child(footer),
        MountMode::PinnedOutOfFlow => col()
            .key("root")
            .size(900.0, 600.0)
            .child(header)
            .child(
                row()
                    .key("body-band")
                    .size(900.0, 508.0)
                    .children([sidebar, inspector]),
            )
            .child(footer)
            .child(scrollport.pin(Some(200.0), Some(44.0), None, None)),
    };
    if s.rtl {
        root = root.dir(Direction::Rtl);
    }
    root
}

#[test]
fn fixed_scrollport_inflow_and_pinned_virtual_remounts_match_reference_bit_for_bit() {
    let vp = (900.0, 600.0);
    for (mode_name, mode) in [
        ("in-flow", MountMode::InFlowWithHeaderAndSidebar),
        ("pinned-oof", MountMode::PinnedOutOfFlow),
    ] {
        for (rtl, scale) in [
            (false, 1.0_f32),
            (false, 1.25),
            (false, 1.5),
            (true, 1.5),
            (false, 2.0),
        ] {
            let make = || {
                let at_log = Rc::new(RefCell::new(Vec::new()));
                let far_log = Rc::new(RefCell::new(Vec::new()));
                let rt = Runtime::new(
                    WorkspaceApp {
                        mode,
                        rtl,
                        composer: TextEdit::new("draft prompt preserved outside boundary"),
                        views: Cell::new(0),
                        at_bottom_log: Rc::clone(&at_log),
                        far_log: Rc::clone(&far_log),
                        clicks: Cell::new(0),
                    },
                    workspace_view,
                    vp,
                    Env::new(true, scale),
                );
                (rt, at_log, far_log)
            };

            let (mut rt_bounded, at_b, far_b) = make();
            let (mut rt_ref_remount, at_r, far_r) = make();
            let (mut rt_ref_rebuild, at_f, far_f) = make();
            rt_ref_remount.set_remount_layout_boundary(false);

            rt_bounded.frame(0.0);
            rt_ref_remount.frame(0.0);
            rt_ref_rebuild.frame(0.0);
            while rt_bounded.frame(DT) | rt_ref_remount.frame(DT) | rt_ref_rebuild.frame(DT) {}

            let total_nodes = rt_bounded.core().tree.nodes.len();
            assert!(
                total_nodes > 1_100,
                "expected >1,100 total nodes, got {total_nodes}"
            );
            assert_bit_exact_parity(
                &rt_bounded,
                &rt_ref_remount,
                vp,
                scale,
                &format!("{mode_name} init"),
            );

            let (views0, bounded0, remounts0) = (
                rt_bounded.state.views.get(),
                rt_bounded.stats.bounded_remounts,
                rt_bounded.stats.remounts,
            );
            // Track by stable node path rather than `NodeId`: evicted unmemoized virtual rows
            // drop their `path_ids` entries on commit and receive fresh `NodeId`s on re-entry,
            // while `VirtualList` retains their measured heights keyed by row index.
            let scrollport_text_paths =
                |rt: &Runtime<WorkspaceApp>| -> std::collections::HashSet<String> {
                    let nodes = &rt.core().tree.nodes;
                    let Some(vp_idx) = nodes
                        .iter()
                        .position(|n| n.key.as_deref() == Some("timeline-vp"))
                    else {
                        return std::collections::HashSet::new();
                    };
                    let mut vp_end = vp_idx + 1;
                    while vp_end < nodes.len()
                        && nodes[vp_end].parent().is_some_and(|p| p >= vp_idx)
                    {
                        vp_end += 1;
                    }
                    nodes[(vp_idx + 1)..vp_end]
                        .iter()
                        .filter(|n| n.text().is_some())
                        .map(|n| n.path.to_string())
                        .collect()
                };
            let (mut max_b_visits, mut max_b_placed, mut max_b_text) = (0usize, 0usize, 0usize);
            let (mut max_r_placed, mut max_r_text) = (0usize, 0usize);
            let mut seen_vp_text = scrollport_text_paths(&rt_bounded);
            let mut exact_new_only_remounts = 0usize;

            for step in 0..36 {
                let delta = if step < 24 { -140.0 } else { 140.0 };
                let c_before = rt_bounded.stats.commits;
                let prev_vp_text = scrollport_text_paths(&rt_bounded);

                rt_bounded.wheel(450.0, 300.0, delta);
                rt_bounded.frame(DT);
                rt_ref_remount.wheel(450.0, 300.0, delta);
                rt_ref_remount.frame(DT);
                rt_ref_rebuild.commit.set_reuse_scale(f32::NAN);
                rt_ref_rebuild.wheel(450.0, 300.0, delta);
                rt_ref_rebuild.frame(DT);

                if rt_bounded.stats.commits > c_before {
                    assert_eq!(
                        rt_bounded.stats.layout_nodes,
                        rt_bounded.stats.layout_total_nodes
                    );
                    let cur_vp_text = scrollport_text_paths(&rt_bounded);
                    let newly_mounted_text = cur_vp_text.difference(&prev_vp_text).count();
                    let reused_vp_text = cur_vp_text.intersection(&prev_vp_text).count();
                    let all_previously_measured = cur_vp_text.is_subset(&seen_vp_text);
                    // On every zero-retry bounded remount where all mounted rows were already
                    // measured, bounded remount visits strictly the 1 exterior text_input
                    // (`composer`) plus newly mounted row text nodes, skipping every clean reused
                    // scrollport row in O(1).
                    if all_previously_measured
                        && reused_vp_text >= 8
                        && rt_bounded.stats.layout_commit_kind == Some("remount_bounded")
                        && rt_bounded.stats.commits == c_before + 1
                    {
                        assert_eq!(
                            rt_bounded.stats.layout_text_visited_nodes,
                            newly_mounted_text + 1,
                            "{mode_name} rtl={rtl} scale={scale} step={step}: bounded remount must visit strictly composer + newly mounted text nodes (reused={reused_vp_text})"
                        );
                        exact_new_only_remounts += 1;
                    }
                    seen_vp_text.extend(cur_vp_text);
                    max_b_visits = max_b_visits.max(rt_bounded.stats.layout_solver_visits);
                    max_b_placed = max_b_placed.max(rt_bounded.stats.layout_placed_nodes);
                    max_b_text = max_b_text.max(rt_bounded.stats.layout_text_visited_nodes);
                    max_r_placed = max_r_placed.max(rt_ref_remount.stats.layout_placed_nodes);
                    max_r_text = max_r_text.max(rt_ref_remount.stats.layout_text_visited_nodes);
                }

                let tag = format!("{mode_name} rtl={rtl} scale={scale} step={step}");
                assert_bit_exact_parity(&rt_bounded, &rt_ref_remount, vp, scale, &tag);
                assert_eq!(
                    visible_elements_bits(&rt_bounded),
                    visible_elements_bits(&rt_ref_rebuild),
                    "{tag}: visible"
                );
                assert_eq!(*at_b.borrow(), *at_r.borrow(), "{tag}: on_at_bottom");
                assert_eq!(
                    *at_b.borrow(),
                    *at_f.borrow(),
                    "{tag}: on_at_bottom vs rebuild"
                );
                assert_eq!(
                    *far_b.borrow(),
                    *far_r.borrow(),
                    "{tag}: on_far_from_bottom"
                );
                assert_eq!(
                    *far_b.borrow(),
                    *far_f.borrow(),
                    "{tag}: on_far_from_bottom vs rebuild"
                );
            }

            assert_eq!(rt_bounded.state.views.get(), views0);
            assert!(rt_bounded.stats.remounts > remounts0);

            for _ in 0..80 {
                let b_busy = rt_bounded.frame(DT);
                let r_busy = rt_ref_remount.frame(DT);
                rt_ref_rebuild.commit.set_reuse_scale(f32::NAN);
                let f_busy = rt_ref_rebuild.frame(DT);
                if !(b_busy || r_busy || f_busy) {
                    break;
                }
            }
            let settled_tag = format!("{mode_name} rtl={rtl} scale={scale} settled");
            assert_bit_exact_parity(&rt_bounded, &rt_ref_remount, vp, scale, &settled_tag);
            assert_bit_exact_parity(&rt_bounded, &rt_ref_rebuild, vp, scale, &settled_tag);

            if rt_bounded.core().commit.layout.supports_subtree_layout() {
                assert!(rt_bounded.stats.bounded_remounts > bounded0);
                assert_eq!(rt_bounded.stats.remount_boundary_blocked_total(), 0);
                assert_eq!(rt_bounded.stats.layout_commit_kind, Some("remount_bounded"));
                assert_eq!(
                    rt_ref_remount.stats.layout_commit_kind,
                    Some("remount_full")
                );
                assert!(
                    max_b_visits > 0 && max_b_visits * 8 < total_nodes,
                    "{max_b_visits} vs {total_nodes}"
                );
                assert!(
                    max_b_placed > 0 && max_b_placed * 4 < max_r_placed,
                    "{max_b_placed} vs {max_r_placed}"
                );
                assert!(
                    max_b_text > 0 && max_b_text <= max_r_text,
                    "{max_b_text} vs {max_r_text}"
                );
                assert!(
                    exact_new_only_remounts > 0,
                    "{mode_name} rtl={rtl} scale={scale}: expected clean reused scrollport rows skipped in O(1) (max_b_text={max_b_text})"
                );
            }

            rt_bounded.click("composer");
            rt_ref_remount.click("composer");
            assert!(
                rt_bounded
                    .elements()
                    .iter()
                    .any(|e| e.key.as_deref() == Some("composer") && e.focused)
            );
            assert_bit_exact_parity(
                &rt_bounded,
                &rt_ref_remount,
                vp,
                scale,
                &format!("{mode_name} focus"),
            );
        }
    }
}

#[test]
fn stick_bottom_pinned_and_unpinned_virtual_remount_preserves_clamp_and_notifications() {
    struct TailApp {
        tail_events: Rc<RefCell<Vec<(bool, bool)>>>,
    }

    fn tail_view(s: &TailApp, _: &mut Cx<TailApp>) -> El {
        let header = row()
            .key("hdr")
            .size(480.0, 40.0)
            .child(text("Pinned Transcript").font(TextStyle::new(14.0, 600.0)));
        let (log_at, log_gap) = (Rc::clone(&s.tail_events), Rc::clone(&s.tail_events));
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                400,
                30.0,
                |_: &TailApp, i| Cow::Owned(format!("t-{i}")),
                |_: &TailApp, i| {
                    row()
                        .w_full()
                        .h(if i % 3 == 0 { 46.0 } else { 28.0 })
                        .child(text(format!("Line {i}")).key("txt"))
                },
            );
        col().size(480.0, 360.0).child(header).child(
            col()
                .key("vp")
                .size(480.0, 320.0)
                .scroll(ScrollSpec { stick_bottom: true })
                .on_at_bottom_if(move |_: &mut TailApp, at| {
                    log_at.borrow_mut().push((true, at));
                    false
                })
                .on_scroll_tail_gap_if(90.0, move |_: &mut TailApp, far| {
                    log_gap.borrow_mut().push((false, far));
                    false
                })
                .child(list),
        )
    }

    let make = || {
        let events = Rc::new(RefCell::new(Vec::new()));
        let rt = Runtime::new(
            TailApp {
                tail_events: Rc::clone(&events),
            },
            tail_view,
            (480.0, 360.0),
            Env::new(true, 1.5),
        );
        (rt, events)
    };
    let (mut rt_b, ev_b) = make();
    let (mut rt_r, ev_r) = make();
    rt_r.set_remount_layout_boundary(false);
    rt_b.frame(0.0);
    rt_r.frame(0.0);
    while rt_b.frame(DT) | rt_r.frame(DT) {}

    for step in 0..40 {
        let dy = if step < 20 { 130.0 } else { -160.0 };
        rt_b.wheel(240.0, 200.0, dy);
        rt_r.wheel(240.0, 200.0, dy);
        rt_b.frame(DT);
        rt_r.frame(DT);
        assert_bit_exact_parity(
            &rt_b,
            &rt_r,
            (480.0, 360.0),
            1.5,
            &format!("tail step {step}"),
        );
        assert_eq!(
            *ev_b.borrow(),
            *ev_r.borrow(),
            "tail notification parity at step {step}"
        );
    }
    if rt_b.core().commit.layout.supports_subtree_layout() {
        assert!(rt_b.stats.bounded_remounts > 0);
        assert_eq!(rt_b.stats.remount_boundary_blocked_total(), 0);
    }
}

#[test]
fn virtual_grid_and_definite_sized_images_admit_remount_layout_boundary() {
    use crate::pixels::Pixels;

    fn view(_: &Pixels, _: &mut Cx<Pixels>) -> El {
        let grid = el().key("shelf").w_full().virtual_grid(
            240,
            (96.0, 96.0),
            |_: &Pixels, i| Cow::Owned(format!("card-{i}")),
            |thumb: &Pixels, i| {
                el().size(96.0, 96.0)
                    .pixels_fit(thumb, crate::SurfaceFit::Fill)
                    .child(text(format!("{i}")).font(TextStyle::new(11.0, 400.0)))
            },
        );
        col()
            .size(400.0, 300.0)
            .child(row().key("hdr").size(400.0, 40.0).child(text("Shelf")))
            .child(
                col()
                    .key("vp")
                    .size(400.0, 260.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(grid),
            )
    }

    let thumb = Pixels::new();
    thumb.set(320, 320, vec![128u8; 320 * 320 * 4]);
    let mut rt_cand = Runtime::new(thumb.clone(), view, (400.0, 300.0), Env::new(true, 1.0));
    let mut rt_ref = Runtime::new(thumb, view, (400.0, 300.0), Env::new(true, 1.0));
    rt_ref.set_remount_layout_boundary(false);
    rt_cand.set_wheel_glide(false);
    rt_ref.set_wheel_glide(false);

    rt_cand.frame(0.0);
    rt_ref.frame(0.0);
    while rt_cand.frame(DT) | rt_ref.frame(DT) {}

    rt_cand.stats.bounded_remounts = 0;
    let remounts0 = rt_cand.stats.remounts;

    for step in 0..10 {
        rt_cand.wheel(200.0, 180.0, -140.0);
        rt_ref.wheel(200.0, 180.0, -140.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        assert_bit_exact_parity(
            &rt_cand,
            &rt_ref,
            (400.0, 300.0),
            1.0,
            &format!("virtual-grid boundary step {step}"),
        );
    }

    assert!(rt_cand.stats.remounts > remounts0, "virtual_grid must remount");
    if rt_cand.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt_cand.stats.bounded_remounts > 0,
            "uniform virtual_grid + definite pixels_fit cards must admit LayoutBoundary: {:?}",
            rt_cand.stats
        );
    }
}
