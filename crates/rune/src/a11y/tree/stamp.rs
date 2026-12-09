//! Cheap `O(1)` / watched-node stamp hashing used by `tree::update_core` and `tree::urgent` to
//! short-circuit unchanged accessibility turns with zero heap allocations.

use super::super::text;
use super::{A11yTree, hash_str, mix, scroll};
use crate::runtime::Node;
use crate::runtime::semantic::{SemanticHost, SemanticView};

/// What a tree update read last time: when none of it moved, nothing it builds can have.
#[derive(Clone, PartialEq, Default)]
pub(super) struct Stamp {
    pub(super) commits: u64,
    pub(super) live_texts: u64,
    pub(super) scrolls: u64,
    pub(super) clip_geometry: Option<u64>,
    pub(super) text_fills: u64,
    pub(super) text_settled: u64,
    pub(super) focus: u64,
    pub(super) caret_sel: u64,
    pub(super) animating: bool,
    pub(super) viewport: (u32, u32, u32),
    pub(super) name: u64,
    pub(super) tooltip: u64,
    pub(super) announced: u32,
}

/// Identifies the node slice `A11yTree::stamp_nodes` was collected from.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct StampKey {
    commits: u64,
    live_texts: u64,
    len: usize,
    at: usize,
}

#[inline]
pub(super) fn focus_hash(view: SemanticView<'_>) -> u64 {
    view.focus_path().map_or(0, hash_str) ^ view.link_focus().map_or(0, |k| k as u64 + 1) << 48
}

#[inline]
pub(super) fn caret_sel_hash(view: SemanticView<'_>) -> u64 {
    let nodes = view.nodes();
    view.caret_browse_endpoints()
        .map_or(0, |(h, ai, a, fi, f)| {
            let row = text::caret_active_descendant(view, h).map_or(0, |r| nodes[r].id.0);
            mix(
                mix(
                    mix(
                        mix(mix(nodes[h].id.0, nodes[ai].id.0), a as u64),
                        nodes[fi].id.0,
                    ),
                    f as u64,
                ),
                row,
            )
        })
}

/// Drawn boxes and ancestor scroll shifts inside `El::a11y_clip` viewports, so paint-only
/// movement (e.g. `Live<[f32; 2]>`) refreshes clipped bounds. `None` without a viewport.
fn clip_geometry(view: SemanticView<'_>) -> Option<u64> {
    let nodes = view.nodes();
    let drawn = view.drawn();
    let drawn_scale = view.drawn_scale();
    let mut clip_root = None;
    let mut geom = None;
    for (i, n) in nodes.iter().enumerate() {
        // In preorder, the first parent before the viewport ends its subtree.
        if clip_root.is_some_and(|root| n.parent().is_none_or(|p| p < root)) {
            clip_root = None;
        }
        if clip_root.is_none() && n.a11y.more.as_deref().is_some_and(|m| m.proxy.clip) {
            clip_root = Some(i);
        }
        if let Some(root) = clip_root {
            let h = geom.get_or_insert(0);
            for v in drawn[i].into_iter().chain(drawn_scale.get(i).copied()) {
                *h = mix(*h, u64::from(v.to_bits()));
            }
            // Outside the viewport, only its ancestors' scroll transforms affect its clip.
            let ancestors =
                std::iter::successors(Some(i), |&p| if i == root { nodes[p].parent() } else { None });
            for v in ancestors
                .filter_map(|p| scroll::scroll_shift(view, p))
                .flatten()
            {
                *h = mix(*h, v.to_bits());
            }
        }
    }
    geom
}

/// Computes the current frame's accessibility stamp while reusing `A11yTree::stamp_nodes` across
/// steady-state turns (zero heap allocations when `stamp_key` holds).
pub(super) fn compute(host: &mut SemanticHost<'_>) -> Stamp {
    let (scrolls, key) = {
        let view = host.view();
        let mut scrolls = 0u64;
        for (id, s) in view.scrolls() {
            scrolls = scrolls.wrapping_add(
                id.0.wrapping_mul(0x9E37_79B9_7F4A_7C15)
                    ^ (s.drawn_x.to_bits() as u64).rotate_left(32)
                    ^ s.drawn.y().to_bits(),
            );
        }
        let nodes = view.nodes();
        let key = StampKey {
            commits: view.commits(),
            live_texts: view.live_text_gen(),
            len: nodes.len(),
            at: nodes.as_ptr() as usize,
        };
        (scrolls, key)
    };
    let (text_fills, text_settled, has_clip) = host
        .with_stamp_slices(|nodes, drawn, drawn_scale, tree: &mut A11yTree| {
            let (mut fills, mut settled) = (0u64, 0u64);
            if tree.stamp_key == Some(key) {
                for &idx in &tree.stamp_nodes {
                    fold_stamp_node(nodes, drawn, drawn_scale, idx, &mut fills, &mut settled);
                }
            } else {
                tree.stamp_nodes.clear();
                tree.has_a11y_clip = false;
                for (idx, n) in nodes.iter().enumerate() {
                    if n.a11y.more.as_deref().is_some_and(|m| m.proxy.clip) {
                        tree.has_a11y_clip = true;
                    }
                    if is_stamp_watched(n) {
                        tree.stamp_nodes.push(idx);
                        fold_stamp_node(nodes, drawn, drawn_scale, idx, &mut fills, &mut settled);
                    }
                }
                tree.stamp_key = Some(key);
            }
            (fills, settled, tree.has_a11y_clip)
        })
        .unwrap_or((0, 0, false));
    let view = host.view();
    #[cfg(test)]
    if super::CHECK_SENT.get() {
        let (mut ref_fills, mut ref_settled) = (0u64, 0u64);
        let nodes = view.nodes();
        let drawn = view.drawn();
        let drawn_scale = view.drawn_scale();
        for idx in 0..nodes.len() {
            fold_stamp_node(
                nodes,
                drawn,
                drawn_scale,
                idx,
                &mut ref_fills,
                &mut ref_settled,
            );
        }
        assert_eq!(
            (text_fills, text_settled),
            (ref_fills, ref_settled),
            "cached stamp_nodes diverged from full node scan",
        );
    }
    let focus = focus_hash(view);
    let caret_sel = caret_sel_hash(view);
    let clip_geom = has_clip.then(|| clip_geometry(view)).flatten();
    let vp = view.viewport();
    Stamp {
        commits: view.commits(),
        live_texts: view.live_text_gen(),
        scrolls,
        clip_geometry: clip_geom,
        text_fills,
        text_settled,
        focus,
        caret_sel,
        animating: view.animating(),
        viewport: (vp.0.to_bits(), vp.1.to_bits(), view.scale().to_bits()),
        name: view.window_title().map_or(0, hash_str),
        tooltip: view.help_tooltip().map_or(0, |(t, r)| {
            mix(
                hash_str(t),
                r[0].to_bits() as u64 ^ (r[1].to_bits() as u64) << 32,
            )
        }),
        announced: view.announcement().said(),
    }
}

#[inline]
fn is_stamp_watched(n: &Node) -> bool {
    !n.is_secure()
        && (n.input.is_some()
            || matches!(n.text_layout(), Some(crate::text::TextLayout::Paragraphs(_)))
            || n.text_spec().is_some_and(|t| t.positioned().is_some()))
}

#[inline]
fn fold_stamp_node(
    nodes: &[Node],
    drawn: &[[f32; 4]],
    drawn_scale: &[f32],
    idx: usize,
    text_fills: &mut u64,
    text_settled: &mut u64,
) {
    let n = &nodes[idx];
    if n.is_secure() {
        return;
    }
    if let Some(tl) = &n.text_layout() {
        if n.input.is_some() {
            *text_fills = mix(*text_fills, tl.address() as u64);
        }
        if let crate::text::TextLayout::Paragraphs(p) = tl {
            *text_settled = mix(mix(*text_settled, n.id.0), u64::from(p.waiting()));
        }
    } else if n.text_spec().is_some_and(|t| t.positioned().is_some()) {
        let d = drawn[idx];
        let z = drawn_scale.get(idx).copied().unwrap_or(1.0);
        *text_settled = mix(
            mix(*text_settled, n.id.0),
            mix(
                u64::from(z.to_bits()),
                u64::from(d[2].to_bits()) ^ (u64::from(d[3].to_bits()) << 32),
            ),
        );
    }
}
