//! Regression tests for nested disjoint soft-fade chaining, `El::clip_in_scroll` inside active
//! scroll spatial scopes, and co-moving nested `Scroll` preservation during `ScrollBlit`.

#![forbid(unsafe_code)]

use rune_motion::NodeId;
use rune_paint::{SpatialNode, pack_clip_radii, pack_fade};
use rune_runtime::runtime::paint::damage_emit::{
    FrameDamageHints, SpatialScrollBlitHint, bg_safe_set, emit_pure_scroll_damage,
};
use rune_runtime::runtime::paint::spatial::{
    DrawChunk, SpatialEntry, SpatialKind, SpatialTree, fade_edge_mask, with_spatial_nodes_enabled,
};

use super::cpu_boot::{self, Scene, Target};
use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, col, el, row};

const CLEAR: [f32; 4] = [0.05, 0.06, 0.08, 1.0];

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn palette(i: usize) -> Color {
    let k = (i % 7) as f32;
    rgb(0.15 + 0.11 * k, 0.85 - 0.10 * k, 0.25 + 0.09 * ((i % 5) as f32))
}

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let core = rt.core();
    let mut scene = Scene::new(&core.instances, &core.text.atlas, &core.images, (w, h), CLEAR)
        .srgb_blend(core.srgb_blend())
        .fade_stops(core.fade_stops());
    let sn = core.spatial_nodes();
    if !sn.is_empty() {
        scene = scene.spatial_nodes(sn);
    }
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

fn max_channel_diff(a: &[u8], b: &[u8]) -> u8 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0)
}

fn copy_rect(dst: &mut [u8], src: &[u8], w: u32, r: [u32; 4]) {
    for y in r[1]..r[3] {
        let row_start = ((y * w + r[0]) * 4) as usize;
        let row_end = ((y * w + r[2]) * 4) as usize;
        dst[row_start..row_end].copy_from_slice(&src[row_start..row_end]);
    }
}

fn assert_hints_oracle(prev: &[u8], fresh: &[u8], w: u32, hints: &FrameDamageHints, label: &str) {
    assert!(hints.full_reason.is_none(), "{label}: unexpected full_reason {:?}", hints.full_reason);
    let mut sim = prev.to_vec();
    if let Some(sb) = hints.scroll_blit {
        let (src, dst) = sb.to_src_dst().expect("valid scroll_blit");
        let bw = dst[2] - dst[0];
        for row_i in 0..(dst[3] - dst[1]) {
            let s0 = (((src[1] + row_i) * w + src[0]) * 4) as usize;
            let d0 = (((dst[1] + row_i) * w + dst[0]) * 4) as usize;
            let n = (bw * 4) as usize;
            sim[d0..d0 + n].copy_from_slice(&prev[s0..s0 + n]);
        }
    }
    for &r in hints.dirty_rects() {
        copy_rect(&mut sim, fresh, w, r);
    }
    assert_eq!(max_channel_diff(&sim, fresh), 0, "{label}: oracle diverged");
}

fn new_rt(view: fn(&(), &mut Cx<()>) -> El, size: (f32, f32), scale: f32) -> Runtime<()> {
    let mut rt = Runtime::new((), view, size, Env::new(true, scale));
    rt.core_mut().reduced_motion = true;
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt
}

fn set_scroll<S: 'static>(rt: &mut Runtime<S>, key: &str, x: Option<f64>, y: Option<f64>) {
    let id = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing scroll node {key:?}"))
        .id;
    let st = rt
        .core_mut()
        .scroll
        .scrolls
        .get_mut(&id)
        .unwrap_or_else(|| panic!("missing scroll state {key:?}"));
    if let Some(vx) = x {
        st.x.offset = vx;
    }
    if let Some(vy) = y {
        st.offset = vy;
    }
}

#[test]
fn spatial_tree_fade_chain_depth_overlap_and_active_window() {
    let mut sp = SpatialTree::default();
    let vp = [0.0, 0.0, 200.0, 200.0];
    sp.begin_pass(false, vp, 1, true);
    let e1 = SpatialEntry {
        parent: 0,
        node_id: NodeId(1),
        kind: SpatialKind::Scroll,
        scroll_axes: [false, true],
        has_edge_fade: true,
        local_clip_px: vp,
        fade: ([0.0, 16.0, 0.0, 16.0], vp),
        ..SpatialEntry::IDENTITY
    };
    let s1 = sp.push_entry(e1, 1.0).expect("s1");
    assert_eq!(sp.soft_fade_edge_mask(s1), 0b1010);
    assert!(sp.can_chain_soft_fade(s1, 0b0101, false), "orthogonal X fade chains");
    assert!(!sp.can_chain_soft_fade(s1, 0b0010, false), "overlapping top fade rejects");

    let inner_clip = [10.0, 20.0, 190.0, 180.0];
    let e2 = SpatialEntry {
        parent: s1,
        node_id: NodeId(2),
        kind: SpatialKind::Scroll,
        scroll_axes: [true, false],
        has_edge_fade: true,
        local_clip_px: inner_clip,
        fade: ([12.0, 0.0, 12.0, 0.0], inner_clip),
        ..SpatialEntry::IDENTITY
    };
    let s2 = sp.push_entry(e2, 1.0).expect("s2");
    assert_eq!((sp.nodes()[usize::from(s2)].meta >> 8) & 0xFF, u32::from(s1));
    let (_, win_clip, win_fade, _) = sp.active_fade_window(s2).expect("combined fade window");
    assert_eq!(win_clip, inner_clip);
    assert_eq!(win_fade, [12.0, 16.0, 12.0, 16.0], "active_fade_window composes outer + inner");
    assert_eq!(fade_edge_mask(win_fade), 0b1111);

    // 4-hop chain succeeds (`depth == 4`), 5th hop rejected (`depth == 5 > MAX_FADE_CHAIN_DEPTH`).
    sp.begin_pass(false, vp, 2, true);
    let mut parent = 0u16;
    for k in 0..4usize {
        let mut f = [0.0f32; 4];
        f[k] = 8.0;
        let bit = 1u8 << k;
        assert!(parent == 0 || sp.can_chain_soft_fade(parent, bit, false), "depth {} chains", k + 1);
        parent = sp
            .push_entry(
                SpatialEntry {
                    parent,
                    node_id: NodeId((k + 10) as u64),
                    kind: SpatialKind::Scroll,
                    local_clip_px: vp,
                    fade: (f, vp),
                    ..SpatialEntry::IDENTITY
                },
                1.0,
            )
            .expect("within MAX_FADE_CHAIN_DEPTH");
    }
    assert!(!sp.can_chain_soft_fade(parent, 0, false), "5th hop exceeds MAX_FADE_CHAIN_DEPTH");
    assert!(
        sp.push_entry(
            SpatialEntry {
                parent,
                node_id: NodeId(99),
                kind: SpatialKind::Scroll,
                local_clip_px: vp,
                ..SpatialEntry::IDENTITY
            },
            1.0,
        )
        .is_none()
    );
}

#[test]
fn nested_scroll_edge_fade_chains_and_scroll_blits() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("outer")
            .size(200.0, 300.0)
            .fill(rgb(0.1, 0.1, 0.1))
            .scroll(ScrollSpec::default())
            .scroll_edge_fade(16.0)
            .child(el().size(200.0, 40.0).shrink_by(0.0).fill(rgb(0.2, 0.25, 0.3)))
            .child(
                row()
                    .key("inner")
                    .size(160.0, 80.0)
                    .shrink_by(0.0)
                    .scroll_x()
                    .scroll_edge_fade(16.0)
                    .children((0..10).map(|i| el().size(40.0, 80.0).shrink_by(0.0).fill(palette(i)))),
            )
            .child(el().size(200.0, 500.0).shrink_by(0.0).fill(rgb(0.15, 0.22, 0.18)))
    }
    let mut off = with_spatial_nodes_enabled(false, || new_rt(view, (200.0, 300.0), 1.0));
    let mut on = with_spatial_nodes_enabled(true, || new_rt(view, (200.0, 300.0), 1.0));
    assert!(on.core().paint.spatial.spilled_nodes.is_empty(), "disjoint nested edge fades must not spill");
    assert_eq!(on.spatial_nodes().len(), 3);
    assert_eq!((on.spatial_nodes()[2].meta >> 8) & 0xFF, 1);

    let mut prev_px = render_cpu(&on, 200, 300);
    for (oy, hx, expect_blit) in [
        (20.0, 0.0, true),
        (40.0, 0.0, true),
        (60.0, 16.0, false),
        (80.0, 16.0, true),
        (100.0, 16.0, true),
    ] {
        let hits_before = on.core().paint.spatial.fast_scroll_hits;
        with_spatial_nodes_enabled(false, || {
            set_scroll(&mut off, "outer", None, Some(oy));
            set_scroll(&mut off, "inner", Some(hx), None);
            let _ = off.build();
        });
        with_spatial_nodes_enabled(true, || {
            set_scroll(&mut on, "outer", None, Some(oy));
            set_scroll(&mut on, "inner", Some(hx), None);
            let _ = on.build();
        });
        assert!(on.core().paint.spatial.fast_scroll_hits > hits_before, "oy={oy} hx={hx}: pure scroll");
        let fresh_px = render_cpu(&on, 200, 300);
        let ref_px = render_cpu(&off, 200, 300);
        assert!(max_channel_diff(&ref_px, &fresh_px) <= 1, "oy={oy} hx={hx}: parity");
        let hints = *on.damage_hints().expect("damage hints");
        if expect_blit {
            assert_eq!(
                hints.scroll_blit,
                Some(SpatialScrollBlitHint { rect: [0, 0, 200, 300], delta: [0, -20] }),
                "oy={oy} hx={hx}: expected ScrollBlit across co-moving nested scroll_x"
            );
        } else {
            assert!(hints.scroll_blit.is_none(), "oy={oy} hx={hx}: diagonal scroll must reject ScrollBlit");
        }
        assert_hints_oracle(&prev_px, &fresh_px, 200, &hints, &format!("oy={oy} hx={hx}"));
        prev_px = fresh_px;
    }
}

#[test]
fn nested_fade_depth_four_chains_five_and_overlap_spill() {
    fn four_disjoint(_: &(), _: &mut Cx<()>) -> El {
        let leaf = el().size(160.0, 300.0).shrink_by(0.0).fill(rgb(0.2, 0.6, 0.8));
        let s4 = col().size(170.0, 170.0).shrink_by(0.0).scroll(ScrollSpec::default()).clip_fade(0.0, 0.0, 0.0, 10.0).child(leaf);
        let s3 = col().size(180.0, 180.0).shrink_by(0.0).scroll(ScrollSpec::default()).clip_fade(0.0, 0.0, 10.0, 0.0).child(s4);
        let s2 = col().size(190.0, 190.0).shrink_by(0.0).scroll(ScrollSpec::default()).clip_fade(0.0, 10.0, 0.0, 0.0).child(s3);
        col().size(200.0, 200.0).scroll(ScrollSpec::default()).clip_fade(10.0, 0.0, 0.0, 0.0).child(s2)
    }
    let off4 = with_spatial_nodes_enabled(false, || new_rt(four_disjoint, (200.0, 200.0), 1.0));
    let on4 = with_spatial_nodes_enabled(true, || new_rt(four_disjoint, (200.0, 200.0), 1.0));
    assert!(on4.core().paint.spatial.spilled_nodes.is_empty());
    assert_eq!(on4.spatial_nodes().len(), 5);
    for sid in 2..=4usize {
        assert_eq!((on4.spatial_nodes()[sid].meta >> 8) & 0xFF, (sid - 1) as u32);
    }
    assert!(max_channel_diff(&render_cpu(&off4, 200, 200), &render_cpu(&on4, 200, 200)) <= 1);

    fn five_deep(_: &(), _: &mut Cx<()>) -> El {
        let leaf = el().size(150.0, 300.0).shrink_by(0.0).fill(rgb(0.2, 0.6, 0.8));
        let s5 = col().size(160.0, 160.0).shrink_by(0.0).scroll(ScrollSpec::default()).clip_fade(0.0, 0.0, 0.0, 10.0).child(leaf);
        let s4 = col().size(170.0, 170.0).shrink_by(0.0).scroll(ScrollSpec::default()).clip_rounded(8.0).child(s5);
        let s3 = col().size(180.0, 180.0).shrink_by(0.0).scroll(ScrollSpec::default()).clip_fade(0.0, 0.0, 10.0, 0.0).child(s4);
        let s2 = col().size(190.0, 190.0).shrink_by(0.0).scroll(ScrollSpec::default()).clip_fade(0.0, 10.0, 0.0, 0.0).child(s3);
        col().size(200.0, 200.0).scroll(ScrollSpec::default()).clip_fade(10.0, 0.0, 0.0, 0.0).child(s2)
    }
    let off5 = with_spatial_nodes_enabled(false, || new_rt(five_deep, (200.0, 200.0), 1.0));
    let on5 = with_spatial_nodes_enabled(true, || new_rt(five_deep, (200.0, 200.0), 1.0));
    assert!(on5.spatial_nodes().is_empty(), "5-deep fade chain must spill safely");
    assert_eq!(max_channel_diff(&render_cpu(&off5, 200, 200), &render_cpu(&on5, 200, 200)), 0);

    fn overlapping_y(_: &(), _: &mut Cx<()>) -> El {
        let leaf = el().size(180.0, 300.0).shrink_by(0.0).fill(rgb(0.8, 0.4, 0.2));
        let inner = col().size(180.0, 180.0).shrink_by(0.0).scroll(ScrollSpec::default()).clip_fade(0.0, 12.0, 0.0, 12.0).child(leaf);
        col().size(200.0, 200.0).scroll(ScrollSpec::default()).clip_fade(0.0, 20.0, 0.0, 20.0).child(inner)
    }
    let off_ov = with_spatial_nodes_enabled(false, || new_rt(overlapping_y, (200.0, 200.0), 1.0));
    let on_ov = with_spatial_nodes_enabled(true, || new_rt(overlapping_y, (200.0, 200.0), 1.0));
    assert!(on_ov.spatial_nodes().is_empty(), "same-axis overlapping nested fade must spill");
    assert_eq!(max_channel_diff(&render_cpu(&off_ov, 200, 200), &render_cpu(&on_ov, 200, 200)), 0);
}

#[test]
fn clip_in_scroll_preserves_scroll_scope_and_spills_under_sticky() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let body = col()
            .size(400.0, 80.0)
            .shrink_by(0.0)
            .clip_rounded(6.0)
            .clip_in_scroll()
            .child(row().children((0..10).map(|i| el().size(40.0, 80.0).shrink_by(0.0).fill(palette(i)))));
        col()
            .key("outer")
            .size(200.0, 300.0)
            .fill(rgb(0.1, 0.1, 0.1))
            .scroll(ScrollSpec::default())
            .scroll_edge_fade(16.0)
            .child(
                col()
                    .key("inner")
                    .size(160.0, 80.0)
                    .shrink_by(0.0)
                    .scroll_x()
                    .scroll_edge_fade(16.0)
                    .child(body),
            )
            .child(el().size(200.0, 500.0).shrink_by(0.0).fill(rgb(0.15, 0.22, 0.18)))
    }
    let mut off = with_spatial_nodes_enabled(false, || new_rt(view, (200.0, 300.0), 1.0));
    let mut on = with_spatial_nodes_enabled(true, || new_rt(view, (200.0, 300.0), 1.0));
    assert!(on.core().paint.spatial.spilled_nodes.is_empty(), "clip_in_scroll must not spill");
    assert_eq!(on.spatial_nodes().len(), 3);
    assert!(max_channel_diff(&render_cpu(&off, 200, 300), &render_cpu(&on, 200, 300)) <= 1);

    // Pure vertical scroll hits fast path and emits ScrollBlit even when inner is the first child chunk.
    let hits0 = on.core().paint.spatial.fast_scroll_hits;
    with_spatial_nodes_enabled(false, || { set_scroll(&mut off, "outer", None, Some(24.0)); let _ = off.build(); });
    with_spatial_nodes_enabled(true, || { set_scroll(&mut on, "outer", None, Some(24.0)); let _ = on.build(); });
    assert!(on.core().paint.spatial.fast_scroll_hits > hits0);
    assert_eq!(
        on.damage_hints().and_then(|h| h.scroll_blit),
        Some(SpatialScrollBlitHint { rect: [0, 0, 200, 300], delta: [0, -24] })
    );
    assert!(max_channel_diff(&render_cpu(&off, 200, 300), &render_cpu(&on, 200, 300)) <= 1);

    // Horizontal scroll of the clip_in_scroll owner forces a rebuild (re-clamping the rounded mask) without spilling.
    let builds0 = on.core().paint.spatial.full_builds;
    with_spatial_nodes_enabled(false, || { set_scroll(&mut off, "inner", Some(75.0), None); let _ = off.build(); });
    with_spatial_nodes_enabled(true, || { set_scroll(&mut on, "inner", Some(75.0), None); let _ = on.build(); });
    assert!(on.core().paint.spatial.full_builds > builds0);
    assert!(on.core().paint.spatial.spilled_nodes.is_empty());
    assert_eq!(on.spatial_nodes().len(), 3);
    assert!(max_channel_diff(&render_cpu(&off, 200, 300), &render_cpu(&on, 200, 300)) <= 1);

    // Subsequent vertical scroll with hx=75 held resumes pure scroll + ScrollBlit.
    let hits1 = on.core().paint.spatial.fast_scroll_hits;
    with_spatial_nodes_enabled(false, || { set_scroll(&mut off, "outer", None, Some(48.0)); let _ = off.build(); });
    with_spatial_nodes_enabled(true, || { set_scroll(&mut on, "outer", None, Some(48.0)); let _ = on.build(); });
    assert!(on.core().paint.spatial.fast_scroll_hits > hits1);
    assert!(on.damage_hints().and_then(|h| h.scroll_blit).is_some());
    assert!(max_channel_diff(&render_cpu(&off, 200, 300), &render_cpu(&on, 200, 300)) <= 1);

    // Ancestor scrollport above an intervening Sticky child scope still spills safely.
    fn sticky_clip(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(160.0, 120.0)
            .scroll(ScrollSpec::default())
            .child(
                col()
                    .size(160.0, 40.0)
                    .shrink_by(0.0)
                    .sticky_top(0.0)
                    .child(
                        col()
                            .size(160.0, 40.0)
                            .clip_rounded(4.0)
                            .clip_in_scroll()
                            .child(el().size(160.0, 40.0).fill(rgb(0.3, 0.5, 0.7))),
                    ),
            )
            .child(el().size(160.0, 240.0).shrink_by(0.0).fill(rgb(0.2, 0.2, 0.2)))
    }
    let on_st = with_spatial_nodes_enabled(true, || new_rt(sticky_clip, (160.0, 120.0), 1.0));
    assert!(on_st.spatial_nodes().is_empty(), "clip_in_scroll inside sticky scope must spill");
}

#[test]
fn emit_pure_scroll_damage_comoving_and_rejection_cases() {
    let vp = [0.0, 0.0, 200.0, 300.0];
    let stamp = (1, 2, 3, 4);
    let make_tree = |nested_fade: [u32; 4], third: bool, rounded: bool| {
        let mut sp = SpatialTree::default();
        sp.begin_pass(false, vp, 1, true);
        sp.entries.push(SpatialEntry::IDENTITY);
        sp.nodes.push(SpatialNode::IDENTITY);
        let c2 = [10.0, 40.0, 190.0, 120.0];
        let mut f2 = nested_fade;
        let round_clip = rounded.then(|| {
            f2[3] = pack_clip_radii(c2, [6.0; 4]);
            (c2, [6.0; 4])
        });
        let s1_e = SpatialEntry { parent: 0, node_id: NodeId(1), kind: SpatialKind::Scroll, local_clip_px: vp, ..SpatialEntry::IDENTITY };
        let s2_e = SpatialEntry { parent: 1, node_id: NodeId(2), kind: SpatialKind::Scroll, local_clip_px: c2, round_clip, ..SpatialEntry::IDENTITY };
        sp.entries.extend([s1_e, s2_e]);
        sp.nodes.push(SpatialNode { offset: [0.0, 0.0], opacity: 1.0, meta: 0, clip: vp, fade: [0; 4] });
        let mut n2 = SpatialNode { offset: [-50.0, 0.0], opacity: 1.0, meta: if rounded { 1 << 8 } else { 0 }, clip: c2, fade: f2 };
        n2.meta = n2.effective_meta();
        sp.nodes.push(n2);
        sp.draw_chunks.push(DrawChunk { chunk_id: 2, revision: 1, spatial_id: 2, range: 0..1, local_bounds: [0, 0, 200, 80] });
        if third {
            let s3_e = SpatialEntry { parent: 2, node_id: NodeId(3), kind: SpatialKind::Scroll, local_clip_px: [20.0, 50.0, 180.0, 110.0], ..SpatialEntry::IDENTITY };
            sp.entries.push(s3_e);
            sp.nodes.push(SpatialNode { offset: [-70.0, 0.0], opacity: 1.0, meta: 0, clip: [20.0, 50.0, 180.0, 110.0], fade: [0; 4] });
            sp.draw_chunks.push(DrawChunk { chunk_id: 3, revision: 1, spatial_id: 3, range: 1..2, local_bounds: [0, 0, 200, 60] });
        }
        bg_safe_set(&mut sp.scroll_bg_safe_mask, 1);
        sp.draw_chunks_stamp = stamp;
        sp.prev_vp_size = Some((200, 300));
        sp.last_damage_gen = 1;
        sp
    };

    let hfade = pack_fade([12.0, 0.0, 12.0, 0.0], [10.0, 40.0, 190.0, 120.0], [10.0, 40.0, 190.0, 120.0]);

    // Unchanged frame is empty.
    let sp0 = make_tree(hfade, false, false);
    let prev0 = sp0.nodes.clone();
    assert!(emit_pure_scroll_damage(&prev0, &sp0, stamp, 1, vp).0.is_empty());

    // 3-level co-moving scroll emits ScrollBlit.
    let mut sp3 = make_tree(hfade, true, false);
    let prev3 = sp3.nodes.clone();
    sp3.nodes[1].offset = [0.0, -24.0];
    sp3.nodes[2].offset = [-50.0, -24.0];
    sp3.nodes[2].clip = [10.0, 16.0, 190.0, 96.0];
    sp3.nodes[3].offset = [-70.0, -24.0];
    sp3.nodes[3].clip = [20.0, 26.0, 180.0, 86.0];
    let (h3, _) = emit_pure_scroll_damage(&prev3, &sp3, stamp, 2, vp);
    assert_eq!(h3.scroll_blit, Some(SpatialScrollBlitHint { rect: [0, 0, 200, 300], delta: [0, -24] }));

    // Rounded + faded co-moving nested scroll emits ScrollBlit when chained to parent.
    let mut sp_r = make_tree(hfade, false, true);
    let prev_r = sp_r.nodes.clone();
    sp_r.nodes[1].offset = [0.0, -24.0];
    sp_r.nodes[2].offset = [-50.0, -24.0];
    sp_r.nodes[2].clip = [10.0, 16.0, 190.0, 96.0];
    let (hr, _) = emit_pure_scroll_damage(&prev_r, &sp_r, stamp, 2, vp);
    assert_eq!(hr.scroll_blit, Some(SpatialScrollBlitHint { rect: [0, 0, 200, 300], delta: [0, -24] }));

    // Counter-scrolled (stationary) nested child rejects ScrollBlit.
    let mut sp_pin = make_tree([0; 4], false, false);
    let prev_pin = sp_pin.nodes.clone();
    sp_pin.nodes[1].offset = [0.0, -24.0];
    assert!(emit_pure_scroll_damage(&prev_pin, &sp_pin, stamp, 2, vp).0.scroll_blit.is_none());

    // Changing nested child fade rejects ScrollBlit.
    let mut sp_fade = make_tree(hfade, false, false);
    let prev_fade = sp_fade.nodes.clone();
    sp_fade.nodes[1].offset = [0.0, -24.0];
    sp_fade.nodes[2].offset = [-50.0, -24.0];
    sp_fade.nodes[2].clip = [10.0, 16.0, 190.0, 96.0];
    sp_fade.nodes[2].fade = [0; 4];
    assert!(emit_pure_scroll_damage(&prev_fade, &sp_fade, stamp, 2, vp).0.scroll_blit.is_none());

    // Stationary sibling scrollport's child with a changed clip rejects ScrollBlit.
    let mut sp_sib = make_tree([0; 4], false, false);
    sp_sib.entries.push(SpatialEntry { parent: 0, node_id: NodeId(3), kind: SpatialKind::Scroll, local_clip_px: [0.0, 0.0, 40.0, 40.0], ..SpatialEntry::IDENTITY });
    sp_sib.entries.push(SpatialEntry { parent: 3, node_id: NodeId(4), kind: SpatialKind::Scroll, local_clip_px: [0.0, 0.0, 20.0, 20.0], ..SpatialEntry::IDENTITY });
    sp_sib.nodes.push(SpatialNode { offset: [0.0, 0.0], opacity: 1.0, meta: 0, clip: [0.0, 0.0, 40.0, 40.0], fade: [0; 4] });
    sp_sib.nodes.push(SpatialNode { offset: [0.0, 0.0], opacity: 1.0, meta: 0, clip: [0.0, 0.0, 20.0, 20.0], fade: [0; 4] });
    let prev_sib = sp_sib.nodes.clone();
    sp_sib.nodes[1].offset = [0.0, -24.0];
    sp_sib.nodes[2].offset = [-50.0, -24.0];
    sp_sib.nodes[2].clip = [10.0, 16.0, 190.0, 96.0];
    sp_sib.nodes[4].clip = [0.0, 0.0, 24.0, 20.0];
    assert!(emit_pure_scroll_damage(&prev_sib, &sp_sib, stamp, 2, vp).0.scroll_blit.is_none());
}

#[test]
fn chained_scroll_with_fill_and_child_isolates_on_entering_outer_fade() {
    fn inner_fill_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("outer")
            .size(200.0, 200.0)
            .fill(rgb(0.0, 0.0, 0.0))
            .scroll(ScrollSpec::default())
            .clip_fade(0.0, 20.0, 0.0, 20.0)
            .child(el().size(200.0, 40.0).shrink_by(0.0).fill(rgb(0.0, 0.0, 0.0)))
            .child(
                row()
                    .key("inner")
                    .size(160.0, 80.0)
                    .shrink_by(0.0)
                    .fill(rgb(1.0, 1.0, 1.0))
                    .scroll_x()
                    .scroll_edge_fade(16.0)
                    .children((0..8).map(|_| el().size(40.0, 80.0).shrink_by(0.0).fill(rgb(1.0, 1.0, 1.0)))),
            )
            .child(el().size(200.0, 300.0).shrink_by(0.0).fill(rgb(0.0, 0.0, 0.0)))
    }
    let init = |view: fn(&(), &mut Cx<()>) -> El, enabled: bool| {
        with_spatial_nodes_enabled(enabled, || {
            let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
            rt.set_srgb_blend(true);
            rt.core_mut().reduced_motion = true;
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            rt
        })
    };
    let mut off = init(inner_fill_view, false);
    let mut on = init(inner_fill_view, true);
    assert_eq!(on.spatial_nodes().len(), 3, "outside outer fade at y=40..120 must chain");
    assert_eq!((on.spatial_nodes()[2].meta >> 8) & 0xFF, 1);

    // Stay outside outer 20 px fade (y=30..110): remains on pure scroll.
    let hits0 = on.core().paint.spatial.fast_scroll_hits;
    with_spatial_nodes_enabled(false, || { set_scroll(&mut off, "outer", None, Some(10.0)); let _ = off.build(); });
    with_spatial_nodes_enabled(true, || { set_scroll(&mut on, "outer", None, Some(10.0)); let _ = on.build(); });
    assert!(on.core().paint.spatial.fast_scroll_hits > hits0);
    assert!(max_channel_diff(&render_cpu(&off, 200, 200), &render_cpu(&on, 200, 200)) <= 1);

    // Enter outer top 20 px fade (y=10..90): must exit pure scroll, spill, and isolate (~54%, not ~79%).
    with_spatial_nodes_enabled(false, || { set_scroll(&mut off, "outer", None, Some(30.0)); let _ = off.build(); });
    with_spatial_nodes_enabled(true, || { set_scroll(&mut on, "outer", None, Some(30.0)); let _ = on.build(); });
    assert!(on.spatial_nodes().is_empty(), "inner fill + children entering outer fade must spill to isolate");
    let ref_px = render_cpu(&off, 200, 200);
    let got_px = render_cpu(&on, 200, 200);
    assert_eq!(max_channel_diff(&ref_px, &got_px), 0, "must match flat isolated blend");
    let sample_r = got_px[(10 * 200 + 20) * 4];
    assert!(sample_r >= 110 && sample_r <= 155, "expected ~50% isolated coverage (not ~75%), got {sample_r}");

    // Descendant card with opaque fill + child inside an unpainted chained inner scrollport.
    fn desc_fill_view(_: &(), _: &mut Cx<()>) -> El {
        let card = col()
            .size(80.0, 40.0)
            .shrink_by(0.0)
            .fill(rgb(1.0, 1.0, 1.0))
            .child(el().size(80.0, 40.0).fill(rgb(1.0, 1.0, 1.0)));
        col()
            .key("outer")
            .size(200.0, 200.0)
            .fill(rgb(0.0, 0.0, 0.0))
            .scroll(ScrollSpec::default())
            .clip_fade(0.0, 20.0, 0.0, 20.0)
            .child(el().size(200.0, 40.0).shrink_by(0.0).fill(rgb(0.0, 0.0, 0.0)))
            .child(
                row()
                    .key("inner")
                    .size(160.0, 80.0)
                    .shrink_by(0.0)
                    .scroll_x()
                    .scroll_edge_fade(16.0)
                    .child(card)
                    .child(el().size(320.0, 80.0).shrink_by(0.0).fill(rgb(0.0, 0.0, 0.0))),
            )
            .child(el().size(200.0, 300.0).shrink_by(0.0).fill(rgb(0.0, 0.0, 0.0)))
    }
    let mut off_d = init(desc_fill_view, false);
    let mut on_d = init(desc_fill_view, true);
    assert_eq!(on_d.spatial_nodes().len(), 3, "card clear of both fades must chain initially");
    with_spatial_nodes_enabled(false, || { set_scroll(&mut off_d, "outer", None, Some(30.0)); let _ = off_d.build(); });
    with_spatial_nodes_enabled(true, || { set_scroll(&mut on_d, "outer", None, Some(30.0)); let _ = on_d.build(); });
    assert!(on_d.spatial_nodes().is_empty(), "descendant fill + child entering outer fade must spill");
    assert_eq!(max_channel_diff(&render_cpu(&off_d, 200, 200), &render_cpu(&on_d, 200, 200)), 0);
}

#[test]
fn chained_scroll_fractional_shared_edge_spills_without_double_aa() {
    // 7.0 pt at 1.5x scale places the shared left hard edge at exact 10.5 device px.
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(200.0, 200.0)
            .pixel_snap(false)
            .fill(rgb(0.0, 0.0, 0.0))
            .child(
                col()
                    .key("outer")
                    .absolute(7.0, 0.0)
                    .size(160.0, 200.0)
                    .pixel_snap(false)
                    .scroll(ScrollSpec::default())
                    .clip_fade(0.0, 20.0, 0.0, 20.0)
                    .child(el().size(160.0, 40.0).shrink_by(0.0).pixel_snap(false).fill(rgb(0.0, 0.0, 0.0)))
                    .child(
                        row()
                            .key("inner")
                            .size(140.0, 80.0)
                            .shrink_by(0.0)
                            .pixel_snap(false)
                            .scroll_x()
                            .clip_fade(0.0, 0.0, 16.0, 0.0)
                            .children((0..8).map(|_| el().size(40.0, 80.0).shrink_by(0.0).pixel_snap(false).fill(rgb(1.0, 1.0, 1.0)))),
                    )
                    .child(el().size(160.0, 240.0).shrink_by(0.0).pixel_snap(false).fill(rgb(0.0, 0.0, 0.0))),
            )
    }
    let init = |enabled: bool| {
        with_spatial_nodes_enabled(enabled, || {
            let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.5));
            rt.set_srgb_blend(true);
            rt.core_mut().reduced_motion = true;
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            // Shift white children past x=10.5 px so SDF coverage is 1.0 and only the clip attenuates.
            set_scroll(&mut rt, "inner", Some(8.0), None);
            let _ = rt.build();
            rt
        })
    };
    let off = init(false);
    let on = init(true);
    assert!(on.spatial_nodes().is_empty(), "shared fractional hard edge at x=10.5 px must spill");
    let ref_px = render_cpu(&off, 300, 300);
    let got_px = render_cpu(&on, 300, 300);
    assert_eq!(max_channel_diff(&ref_px, &got_px), 0, "fractional edge must match flat coverage");
    let edge_r = got_px[(100 * 300 + 10) * 4];
    assert!(edge_r >= 115 && edge_r <= 140, "expected ~50% edge AA (not ~25%), got {edge_r}");

    // Unit-check `has_dup_aa_frac_clip` boundaries directly.
    let check_pair = |parent_clip: [f32; 4], parent_fade: [f32; 4], child_clip: [f32; 4], child_fade: [f32; 4], child_round: bool| {
        let mut sp = SpatialTree::default();
        sp.begin_pass(false, [0.0, 0.0, 200.0, 200.0], 1, true);
        let s1 = sp.push_entry(SpatialEntry {
            parent: 0, node_id: NodeId(1), kind: SpatialKind::Scroll,
            local_clip_px: parent_clip, fade: (parent_fade, parent_clip), ..SpatialEntry::IDENTITY
        }, 1.0).unwrap();
        let s2 = sp.push_entry(SpatialEntry {
            parent: s1, node_id: NodeId(2), kind: SpatialKind::Scroll,
            local_clip_px: child_clip, fade: (child_fade, child_clip),
            round_clip: child_round.then_some((child_clip, [6.0; 4])), ..SpatialEntry::IDENTITY
        }, 1.0).unwrap();
        sp.has_dup_aa_frac_clip(s2)
    };
    let z = [0.0; 4];
    let vfade = [0.0, 20.0, 0.0, 20.0];
    let hfade = [0.0, 0.0, 16.0, 0.0];
    assert!(check_pair([10.5, 0.0, 200.0, 200.0], vfade, [10.5, 40.0, 180.0, 120.0], hfade, false));
    assert!(check_pair([10.5, 0.0, 200.0, 200.0], vfade, [10.25, 40.0, 180.0, 120.0], hfade, false));
    assert!(!check_pair([10.25, 0.0, 200.0, 200.0], vfade, [11.5, 40.0, 180.0, 120.0], hfade, false));
    assert!(!check_pair([10.0, 0.0, 200.0, 200.0], vfade, [10.0, 40.0, 180.0, 120.0], hfade, false));
    assert!(check_pair([0.0, 0.0, 200.0, 200.0], vfade, [10.0, 10.5, 180.0, 120.0], hfade, false));
    assert!(!check_pair([0.0, 0.0, 200.0, 200.0], vfade, [10.0, 50.5, 180.0, 120.0], hfade, false));
    assert!(check_pair([10.5, 0.0, 200.0, 200.0], vfade, [20.0, 40.0, 180.0, 120.0], z, true));
}

#[test]
fn idle_rest_preserves_chained_fade_isolation_across_paint_keep_and_scroll() {
    fn desc_fill_view(tick: &u32, _: &mut Cx<u32>) -> El {
        let card = col()
            .key("card")
            .size(80.0, 40.0)
            .shrink_by(0.0)
            .fill(rgb(1.0, 1.0, 1.0))
            .child(el().key("card-child").size(80.0, 40.0).fill(rgb(1.0, 1.0, 1.0)));
        col()
            .key("outer")
            .size(200.0, 200.0)
            .fill(rgb(0.0, 0.0, 0.0))
            .scroll(ScrollSpec::default())
            .clip_fade(0.0, 20.0, 0.0, 20.0)
            .child(el().key("hdr").size(200.0, 40.0).shrink_by(0.0).radius(*tick as f32).fill(rgb(0.0, 0.0, 0.0)))
            .child(
                row()
                    .key("inner")
                    .size(160.0, 80.0)
                    .shrink_by(0.0)
                    .scroll_x()
                    .scroll_edge_fade(16.0)
                    .child(card)
                    .child(el().key("pad").size(320.0, 80.0).shrink_by(0.0).fill(rgb(0.0, 0.0, 0.0))),
            )
            .child(el().key("tail").size(200.0, 300.0).shrink_by(0.0).fill(rgb(0.0, 0.0, 0.0)))
    }
    let init = |enabled: bool| {
        with_spatial_nodes_enabled(enabled, || {
            let mut rt = Runtime::new(0u32, desc_fill_view, (200.0, 200.0), Env::new(true, 1.0));
            rt.set_srgb_blend(true);
            rt.core_mut().reduced_motion = true;
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            rt
        })
    };
    let mut off = init(false);
    let mut on = init(true);
    // Per-Runtime flag: execute real PaintKeep copies in debug builds rather than the verify pass.
    on.set_paint_keep_copies(true);
    assert_eq!(on.spatial_nodes().len(), 3);

    // Control rebuild on the next frame (before rest): dirty only `hdr` radius so `frame()` advances
    // the keep frame counter and copies `card`, `card-child`, `pad`, and `tail` via PaintKeep.
    let builds0 = on.core().paint.spatial.full_builds;
    with_spatial_nodes_enabled(false, || { off.update(|t, tx| { *t = 1; tx.instant(); }); off.frame(1.0 / 60.0); });
    with_spatial_nodes_enabled(true, || { on.update(|t, tx| { *t = 1; tx.instant(); }); on.frame(1.0 / 60.0); });
    let builds_ctrl = on.core().paint.spatial.full_builds;
    assert!(builds_ctrl > builds0, "control rebuild must execute a full build");
    let kept_control = on.paint_keep_last_kept();
    assert!(kept_control >= 4, "control rebuild must copy card subtree + siblings via PaintKeep, got {kept_control}");
    assert_eq!(on.spatial_nodes().len(), 3);

    // Idle rest drops fade_iso_rects and clears pure_scroll_stamp (call twice to confirm latch).
    on.core_mut().paint.spatial.rest(true);
    on.core_mut().paint.spatial.rest(true);
    assert!(on.core().paint.spatial.pure_scroll_stamp.is_none());

    // Step 1: full rebuild on the next frame at y=30..70 (still outside outer 20 px fade) must
    // refuse PaintKeep inside the chained scope (repainting `card`, `card-child`, and `pad`),
    // repopulate fade_iso_rects, and re-arm pure scroll.
    with_spatial_nodes_enabled(false, || {
        set_scroll(&mut off, "outer", None, Some(10.0));
        off.update(|t, tx| { *t = 2; tx.instant(); });
        off.frame(1.0 / 60.0);
    });
    with_spatial_nodes_enabled(true, || {
        set_scroll(&mut on, "outer", None, Some(10.0));
        on.update(|t, tx| { *t = 2; tx.instant(); });
        on.frame(1.0 / 60.0);
    });
    let builds_rest = on.core().paint.spatial.full_builds;
    assert!(builds_rest > builds_ctrl, "post-rest step must execute a full build");
    let kept_post_rest = on.paint_keep_last_kept();
    assert!(
        kept_post_rest + 3 <= kept_control,
        "post-rest rebuild must repaint the 3 nodes inside chained scope: ctrl={kept_control} post={kept_post_rest}",
    );
    assert_eq!(on.spatial_nodes().len(), 3);
    assert!(on.core().paint.spatial.pure_scroll_stamp.is_some());
    assert!(max_channel_diff(&render_cpu(&off, 200, 200), &render_cpu(&on, 200, 200)) <= 1);

    // Step 2: pure scroll into outer top 20 px fade (y=10..50) must still spill and isolate.
    with_spatial_nodes_enabled(false, || { set_scroll(&mut off, "outer", None, Some(30.0)); let _ = off.build(); });
    with_spatial_nodes_enabled(true, || { set_scroll(&mut on, "outer", None, Some(30.0)); let _ = on.build(); });
    assert!(on.spatial_nodes().is_empty(), "idle rest must not lose fade isolation on subsequent pure scroll");
    assert_eq!(max_channel_diff(&render_cpu(&off, 200, 200), &render_cpu(&on, 200, 200)), 0);
}

#[test]
fn sticky_descendant_inside_chained_clip_fade_tracks_isolation_and_propagation() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let card = col()
            .size(40.0, 40.0)
            .shrink_by(0.0)
            .fill(rgb(1.0, 1.0, 1.0))
            .child(el().size(40.0, 40.0).fill(rgb(1.0, 1.0, 1.0)));
        let sticky = col()
            .size(40.0, 40.0)
            .shrink_by(0.0)
            .sticky_left(0.0)
            .child(card);
        col()
            .key("outer")
            .size(200.0, 200.0)
            .fill(rgb(0.0, 0.0, 0.0))
            .scroll(ScrollSpec::default())
            .clip_fade(0.0, 20.0, 0.0, 20.0)
            .child(el().size(200.0, 40.0).shrink_by(0.0).fill(rgb(0.0, 0.0, 0.0)))
            .child(
                row()
                    .key("inner")
                    .size(160.0, 80.0)
                    .shrink_by(0.0)
                    .scroll_x()
                    .clip_fade(0.0, 0.0, 16.0, 0.0)
                    .child(sticky)
                    .child(el().size(320.0, 80.0).shrink_by(0.0).fill(rgb(0.0, 0.0, 0.0))),
            )
            .child(el().size(200.0, 300.0).shrink_by(0.0).fill(rgb(0.0, 0.0, 0.0)))
    }
    let init = |enabled: bool| {
        with_spatial_nodes_enabled(enabled, || {
            let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
            rt.set_srgb_blend(true);
            rt.core_mut().reduced_motion = true;
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            rt
        })
    };
    let mut off = init(false);
    let mut on = init(true);
    assert_eq!(on.spatial_nodes().len(), 4, "outer + chained inner + sticky child must open");
    assert!(on.core().paint.spatial.has_chained_fade(3), "sticky child inherits chained_fade_mask");

    // Horizontal scroll pins sticky at x=0..40 (clear of fades): stays on pure scroll.
    let hits0 = on.core().paint.spatial.fast_scroll_hits;
    with_spatial_nodes_enabled(false, || { set_scroll(&mut off, "inner", Some(20.0), None); let _ = off.build(); });
    with_spatial_nodes_enabled(true, || { set_scroll(&mut on, "inner", Some(20.0), None); let _ = on.build(); });
    assert!(on.core().paint.spatial.fast_scroll_hits > hits0);
    assert!(max_channel_diff(&render_cpu(&off, 200, 200), &render_cpu(&on, 200, 200)) <= 1);

    // Vertical scroll pushes sticky's filled card into outer's top 20 px fade: must spill & isolate.
    with_spatial_nodes_enabled(false, || { set_scroll(&mut off, "outer", None, Some(30.0)); let _ = off.build(); });
    with_spatial_nodes_enabled(true, || { set_scroll(&mut on, "outer", None, Some(30.0)); let _ = on.build(); });
    assert!(on.spatial_nodes().is_empty(), "sticky descendant entering outer fade must spill to isolate");
    assert_eq!(max_channel_diff(&render_cpu(&off, 200, 200), &render_cpu(&on, 200, 200)), 0);

    // RigidTranslate under a chained scope inherits chained_fade_mask and rejects fractional overlap.
    let mut sp = SpatialTree::default();
    let vp = [0.0, 0.0, 200.0, 200.0];
    sp.begin_pass(false, vp, 1, true);
    let s1 = sp.push_entry(SpatialEntry {
        parent: 0, node_id: NodeId(1), kind: SpatialKind::Scroll,
        local_clip_px: vp, fade: ([0.0, 20.0, 0.0, 20.0], vp), ..SpatialEntry::IDENTITY
    }, 1.0).unwrap();
    let s2 = sp.push_entry(SpatialEntry {
        parent: s1, node_id: NodeId(2), kind: SpatialKind::Scroll,
        local_clip_px: [0.0, 40.0, 160.0, 120.0], fade: ([0.0, 0.0, 16.0, 0.0], [0.0, 40.0, 160.0, 120.0]),
        ..SpatialEntry::IDENTITY
    }, 1.0).unwrap();
    sp.mark_chained_fade(s2);
    let s_rigid = sp.push_entry(SpatialEntry {
        parent: s2, node_id: NodeId(3), kind: SpatialKind::RigidTranslate,
        local_clip_px: [0.0, 40.0, 160.0, 120.0], ..SpatialEntry::IDENTITY
    }, 1.0).unwrap();
    assert!(sp.has_chained_fade(s_rigid));
    let s_live = sp.push_entry(SpatialEntry {
        parent: s2, node_id: NodeId(4), kind: SpatialKind::LiveRect, ..SpatialEntry::IDENTITY
    }, 1.0).unwrap();
    assert!(sp.has_chained_fade(s_live));
    assert!(sp.push_entry(SpatialEntry {
        parent: s2, node_id: NodeId(5), kind: SpatialKind::RigidTranslate,
        local_clip_px: [0.0, 40.0, 150.5, 120.0], ..SpatialEntry::IDENTITY
    }, 1.0).is_none(), "fractional RigidTranslate inside ancestor fade must be rejected");
    assert_eq!(sp.nodes().len(), 5);
}
