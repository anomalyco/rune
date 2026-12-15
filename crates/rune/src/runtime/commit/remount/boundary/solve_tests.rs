//! Bit-exact parity and reused-span placement tests for `try_solve_remount_boundary` on
//! masonry-style virtual strips with fixed-size `.absolute(..)` OOF cards, percentage-positioned
//! `.absolute_frac(..)` OOF overlays, and auto-sized `.absolute(..)` OOF labels.

use std::borrow::Cow;
use std::cell::Cell;

use crate::el::{GrowthSpec, col, el, row, text};
use crate::runtime::Runtime;
use crate::{Cx, El, Env, ScrollSpec, TextStyle};

const DT: f64 = 1.0 / 120.0;
const STRIP_H: f32 = 180.0;
const STRIP_COUNT: usize = 40;
const CARDS_PER_STRIP: usize = 6;

struct MasonryState {
    views: Cell<usize>,
}

fn masonry_card(strip_idx: usize, card_idx: usize) -> El {
    let col_idx = card_idx % 3;
    let row_idx = card_idx / 3;
    let x = col_idx as f32 * 210.0;
    let y = row_idx as f32 * 86.0;
    let card_h = 74.0 + ((strip_idx + card_idx) % 3) as f32 * 4.0;
    col()
        .key(format!("card-{strip_idx}-{card_idx}"))
        .size(196.0, card_h)
        .px(8.0)
        .py(6.0)
        .gap(4.0)
        .absolute(x, y)
        .child(
            row()
                .w_full()
                .gap(4.0)
                .child(
                    text(format!("Card {strip_idx}:{card_idx}"))
                        .font(TextStyle::new(12.0, 600.0))
                        .truncate()
                        .grow(1.0),
                )
                .child(el().size(6.0, 6.0)),
        )
        .child(
            text(format!("Subtitle row {strip_idx}"))
                .font(TextStyle::new(10.5, 400.0))
                .truncate(),
        )
        // Percentage-positioned OOF badge inside the fixed-size OOF card.
        .child(
            el()
                .key("pct-badge")
                .size(14.0, 10.0)
                .absolute_frac(0.85, 0.15),
        )
}

fn masonry_strip(strip_idx: usize) -> El {
    let mut children = Vec::with_capacity(CARDS_PER_STRIP + 1);
    for card_idx in 0..CARDS_PER_STRIP {
        children.push(masonry_card(strip_idx, card_idx));
    }
    // Auto-sized `.absolute(..)` OOF sibling alongside fixed-size OOF cards.
    children.push(
        row()
            .key(format!("strip-tag-{strip_idx}"))
            .px(4.0)
            .absolute(4.0, STRIP_H - 18.0)
            .child(text(format!("S{strip_idx}")).font(TextStyle::new(9.5, 500.0))),
    );
    el().w_full().h(STRIP_H).children(children)
}

fn masonry_view(s: &MasonryState, _: &mut Cx<MasonryState>) -> El {
    s.views.set(s.views.get() + 1);
    col()
        .w_full()
        .h_full()
        .child(
            row()
                .key("header")
                .w_full()
                .h(40.0)
                .px(12.0)
                .child(text("Masonry Shelf").font(TextStyle::new(14.0, 600.0))),
        )
        .child(
            col()
                .key("shelf-scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("masonry-shelf")
                        .w_full()
                        .px(16.0)
                        .py(16.0)
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            STRIP_COUNT,
                            STRIP_H,
                            |_: &MasonryState, i| Cow::Owned(format!("ms-{i}")),
                            |_: &MasonryState, i| masonry_strip(i),
                        )
                        .virtual_overscan(1.0, 0.5),
                ),
        )
}

fn assert_nodes_bit_exact(
    rt_bounded: &Runtime<MasonryState>,
    rt_ref: &Runtime<MasonryState>,
    label: &str,
) {
    let a_core = rt_bounded.core();
    let b_core = rt_ref.core();
    assert_eq!(a_core.tree.nodes.len(), b_core.tree.nodes.len(), "{label}: node count");
    for (i, (a, b)) in a_core.tree.nodes.iter().zip(b_core.tree.nodes.iter()).enumerate() {
        assert_eq!(a.path.as_str(), b.path.as_str(), "{label}: path {i}");
        assert_eq!(
            [a.local.x.to_bits(), a.local.y.to_bits(), a.local.w.to_bits(), a.local.h.to_bits()],
            [b.local.x.to_bits(), b.local.y.to_bits(), b.local.w.to_bits(), b.local.h.to_bits()],
            "{label}: local {i} ({:?})",
            a.path.as_str(),
        );
        assert_eq!(
            a.target.map(f32::to_bits),
            b.target.map(f32::to_bits),
            "{label}: target {i} ({:?})",
            a.path.as_str(),
        );
        assert_eq!(
            a_core.tree.tables.node_inset(a).map(f32::to_bits),
            b_core.tree.tables.node_inset(b).map(f32::to_bits),
            "{label}: inset {i} ({:?})",
            a.path.as_str(),
        );
        let ba = a_core.commit.layout.box_layout(a.taffy);
        let bb = b_core.commit.layout.box_layout(b.taffy);
        assert_eq!(
            ([ba.x.to_bits(), ba.y.to_bits(), ba.w.to_bits(), ba.h.to_bits()], ba.inset.map(f32::to_bits)),
            ([bb.x.to_bits(), bb.y.to_bits(), bb.w.to_bits(), bb.h.to_bits()], bb.inset.map(f32::to_bits)),
            "{label}: taffy box_layout {i} ({:?})",
            a.path.as_str(),
        );
    }
}

#[test]
fn masonry_oof_strips_preserve_bit_exact_parity_and_skip_reused_span_placement() {
    let vp = (720.0, 520.0);
    for scale in [1.0_f32, 1.25, 1.5, 2.0] {
        let mut rt_bounded = Runtime::new(
            MasonryState { views: Cell::new(0) },
            masonry_view,
            vp,
            Env::new(true, scale),
        );
        let mut rt_ref = Runtime::new(
            MasonryState { views: Cell::new(0) },
            masonry_view,
            vp,
            Env::new(true, scale),
        );
        rt_ref.set_remount_layout_boundary(false);

        rt_bounded.frame(0.0);
        rt_ref.frame(0.0);
        while rt_bounded.frame(DT) | rt_ref.frame(DT) {}
        assert_nodes_bit_exact(&rt_bounded, &rt_ref, &format!("scale={scale} init"));

        let views0 = rt_bounded.state.views.get();
        let bounded0 = rt_bounded.stats.bounded_remounts;
        let mut saw_clean_span_savings = false;

        for step in 0..24 {
            let delta = if step < 16 { -190.0 } else { 190.0 };
            let commits_before = rt_bounded.stats.commits;
            rt_bounded.wheel(320.0, 260.0, delta);
            rt_bounded.frame(DT);
            rt_ref.wheel(320.0, 260.0, delta);
            rt_ref.frame(DT);

            assert_nodes_bit_exact(&rt_bounded, &rt_ref, &format!("scale={scale} step={step}"));
            if rt_bounded.stats.commits > commits_before
                && rt_bounded.stats.layout_commit_kind == Some("remount_bounded")
            {
                let total = rt_bounded.core().tree.nodes.len();
                // Reused masonry strips with fixed-size OOF cards skip per-node `box_layout` placement.
                if rt_bounded.stats.layout_placed_nodes * 2 < total {
                    saw_clean_span_savings = true;
                }
            }
        }

        assert_eq!(rt_bounded.state.views.get(), views0, "scale={scale}: pure virtual remount");
        if rt_bounded.core().commit.layout.supports_subtree_layout() {
            assert!(rt_bounded.stats.bounded_remounts > bounded0, "scale={scale}: must use LayoutBoundary");
            assert_eq!(rt_bounded.stats.remount_boundary_blocked_total(), 0, "scale={scale}: zero blockers");
            #[cfg(not(feature = "baseline-taffy"))]
            assert!(
                saw_clean_span_savings,
                "scale={scale}: reused stationary OOF strips must skip per-node interior box_layout placement",
            );
            #[cfg(feature = "baseline-taffy")]
            let _ = saw_clean_span_savings;
        }
    }
}