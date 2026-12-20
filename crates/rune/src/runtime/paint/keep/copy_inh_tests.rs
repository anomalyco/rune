//! Unit and runtime parity tests for `HAS_OWN_INH_HANDLE`, fused `remap_kept_inh_range`,
//! `remap_kept_inh_cold_uncached`, `fold_child_into`, and `remap_shift_origins_range`.

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;

use super::*;
use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, TextStyle, col, el, text};
use rune_runtime::runtime::paint::inh::{self, Inh, InhCold};
use rune_runtime::runtime::paint::state::pixel_snap;

fn snap_parent(x: f32, y: f32) -> pixel_snap::Parent {
    let rest = pixel_snap::Rest {
        exact: [x, y, x + 40.0, y + 20.0],
        at: [x.round(), y.round(), (x + 40.0).round(), (y + 20.0).round()],
    };
    pixel_snap::Parent {
        rest,
        now: rest,
        left: [0.0; 4],
    }
}

fn assert_instances_eq(
    a: &[crate::render::Instance],
    b: &[crate::render::Instance],
    label: &str,
) {
    assert_eq!(a.len(), b.len(), "{label}: instance count mismatch");
    for (idx, (ia, ib)) in a.iter().zip(b).enumerate() {
        assert_eq!(ia.rect.map(f32::to_bits), ib.rect.map(f32::to_bits), "{label}[{idx}].rect");
        assert_eq!(ia.radii.map(f32::to_bits), ib.radii.map(f32::to_bits), "{label}[{idx}].radii");
        assert_eq!(ia.fill.map(f32::to_bits), ib.fill.map(f32::to_bits), "{label}[{idx}].fill");
        assert_eq!(ia.border.map(f32::to_bits), ib.border.map(f32::to_bits), "{label}[{idx}].border");
        assert_eq!(ia.params.map(f32::to_bits), ib.params.map(f32::to_bits), "{label}[{idx}].params");
        assert_eq!(ia.clip.map(f32::to_bits), ib.clip.map(f32::to_bits), "{label}[{idx}].clip");
        assert_eq!(ia.fade, ib.fade, "{label}[{idx}].fade");
        if ia.kind() == Some(crate::render::Kind::Glyph) && ia.radii[3] == 0.0 {
            assert_eq!(
                [ia.uv[2], ia.uv[3]].map(f32::to_bits),
                [ib.uv[2], ib.uv[3]].map(f32::to_bits),
                "{label}[{idx}].uv[2..4]",
            );
        } else {
            assert_eq!(ia.uv.map(f32::to_bits), ib.uv.map(f32::to_bits), "{label}[{idx}].uv");
        }
    }
}

fn assert_own_inh_flag_invariant<S: 'static>(rt: &Runtime<S>, label: &str) {
    let core = rt.core();
    let k = core.paint.keep.or_init();
    let nodes = &core.tree.nodes;
    let inh_scratch = &core.paint.inh_scratch;
    for (idx, n) in nodes.iter().enumerate() {
        let h = inh_scratch[idx];
        let differs = match n.parent() {
            Some(p) => {
                let ph = inh_scratch[p];
                h.cold != ph.cold || h.clip_id != ph.clip_id || h.mod_id != ph.mod_id
            }
            None => h.cold != 0 || h.clip_id != inh::CLIP_DEFAULT || h.mod_id != 0,
        };
        if differs {
            let mut cur = Some(idx);
            while let Some(c) = cur {
                if k.recs[c].keep() {
                    assert_ne!(
                        k.shift[c].extra_flags & shift::HAS_OWN_INH_HANDLE,
                        0,
                        "{label}: keepable node {c} (ancestor of {idx}) missing HAS_OWN_INH_HANDLE",
                    );
                }
                cur = nodes[c].parent();
            }
        }
    }
}

#[test]
fn has_own_inh_handle_and_keep_copy_siblings_remap_parity() {
    #[derive(Clone, Default)]
    struct State {
        tick: u32,
    }

    const ROW_KEYS: [&str; 16] = [
        "r0", "r1", "r2", "r3", "r4", "r5", "r6", "r7",
        "r8", "r9", "r10", "r11", "r12", "r13", "r14", "r15",
    ];
    const WRAP_KEYS: [&str; 16] = [
        "w0", "w1", "w2", "w3", "w4", "w5", "w6", "w7",
        "w8", "w9", "w10", "w11", "w12", "w13", "w14", "w15",
    ];

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let font = TextStyle::new(12.0, 400.0);
        let tf = if s.tick % 2 == 0 { Color::WHITE } else { Color::BLACK };
        let mut stack = col().key("stack").w_full();
        for (idx, (&rk, &wk)) in ROW_KEYS.iter().zip(&WRAP_KEYS).enumerate() {
            let child = match idx {
                0 | 2 | 6 => crate::memo(wk, (), move || {
                    col()
                        .key(rk)
                        .w_full()
                        .h(20.0)
                        .hover(Color::WHITE.alpha(0.08))
                        .child(text("Row").font(font).color(Color::WHITE))
                }),
                3 => crate::memo(wk, (), move || {
                    col()
                        .key(rk)
                        .w_full()
                        .h(20.0)
                        .opacity(0.6)
                        .child(el().w_full().h(20.0).fill(Color::WHITE))
                }),
                4 => crate::memo(wk, (), move || {
                    col()
                        .key(rk)
                        .w_full()
                        .h(20.0)
                        .clip_rounded(6.0)
                        .child(el().w_full().h(20.0).fill(Color::WHITE))
                }),
                _ => crate::memo(wk, (), move || {
                    el().key(rk).w_full().h(20.0).fill(Color::WHITE)
                }),
            };
            stack = stack.child(child);
        }
        // Dirty tail sibling forces `stack` to repaint while coalescing preceding clean rows.
        stack = stack.child(el().key("tick").w_full().h(20.0).fill(tf));
        col().key("root").size(240.0, 120.0).child(
            col()
                .key("vp")
                .size(240.0, 120.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .clip_fade(0.0, 12.0, 0.0, 12.0)
                .child(stack),
        )
    }

    let env = Env::new(true, 1.0);
    let mut rt = Runtime::new(State { tick: 0 }, view, (240.0, 120.0), env);
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    assert_own_inh_flag_invariant(&rt, "frame0");

    let node_ix = |r: &Runtime<State>, k: &str| {
        r.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some(k)).expect(k)
    };
    let (r0_ix, r1_ix, r3_ix, r4_ix, r12_ix) = (
        node_ix(&rt, "r0"),
        node_ix(&rt, "r1"),
        node_ix(&rt, "r3"),
        node_ix(&rt, "r4"),
        node_ix(&rt, "r12"),
    );
    {
        let core = rt.core();
        let k = core.paint.keep.or_init();
        assert_ne!(k.shift[r0_ix].extra_flags & shift::HAS_OWN_INH_HANDLE, 0, "hovered visible row");
        assert_eq!(k.shift[r1_ix].extra_flags & shift::HAS_OWN_INH_HANDLE, 0, "plain visible sibling");
        assert_ne!(k.shift[r3_ix].extra_flags & shift::HAS_OWN_INH_HANDLE, 0, "opacity row");
        assert_ne!(k.shift[r4_ix].extra_flags & shift::HAS_OWN_INH_HANDLE, 0, "rounded clip row");
        assert_eq!(k.shift[r12_ix].extra_flags & shift::HAS_OWN_INH_HANDLE, 0, "plain offscreen row");
    }

    let mut prev_cold_len = 0usize;
    for step in 1u32..=3 {
        rt.update(|s, tx| {
            tx.instant();
            s.tick = step;
        });
        reset_sibling_bulk_copy_stats();
        rt.frame(f64::from(step) / 60.0);
        let (bulk_calls, absorbed) = sibling_bulk_copy_stats();
        if step >= 2 {
            assert!(
                bulk_calls >= 1 && absorbed >= 4,
                "step={step}: expected sibling bulk copy, got ({bulk_calls}, {absorbed})",
            );
        }
        assert_eq!(rt.paint_keep_mismatches(), 0, "step={step}");
        assert_own_inh_flag_invariant(&rt, &format!("step={step}"));

        let mut fresh = Runtime::new(rt.state.clone(), view, (240.0, 120.0), env);
        fresh.frame(0.0);
        assert_instances_eq(rt.instances(), fresh.instances(), &format!("step={step}"));

        let a = rt.core();
        let b = fresh.core();
        assert_eq!(a.paint.inh_scratch.len(), b.paint.inh_scratch.len());
        for idx in 0..a.paint.inh_scratch.len() {
            let (ha, hb) = (&a.paint.inh_scratch[idx], &b.paint.inh_scratch[idx]);
            assert!(a.paint.inh_cold_of(ha) == b.paint.inh_cold_of(hb), "step={step} idx={idx} cold");
            let (ca, pca) = a.paint.inh_clips_of(ha);
            let (cb, pcb) = b.paint.inh_clips_of(hb);
            assert_eq!(ca.map(f32::to_bits), cb.map(f32::to_bits), "step={step} idx={idx} clip");
            assert_eq!(pca.map(f32::to_bits), pcb.map(f32::to_bits), "step={step} idx={idx} paint_clip");
            assert!(a.paint.inh_mod_of(ha).eq_bits(b.paint.inh_mod_of(hb)), "step={step} idx={idx} mod");
        }
        let cold_len = a.paint.inh_cold.len();
        if step == 1 {
            prev_cold_len = cold_len;
        } else {
            assert!(
                cold_len <= prev_cold_len,
                "step={step}: inh_cold grew from {prev_cold_len} to {cold_len}",
            );
        }
    }

    // Verify `remap_kept_inh_cold_uncached` reuses matching `parent_cold` and bypasses the 8-entry
    // tail scan for `snap_parent.is_some()` entries after `cold_remap` misses.
    let mut sp_a = InhCold::DEFAULT;
    sp_a.snap_parent = Some(snap_parent(0.0, 20.0));
    let mut sp_b = InhCold::DEFAULT;
    sp_b.snap_parent = Some(snap_parent(0.0, 40.0));
    let nodes = &rt.core().tree.nodes;
    let r0_parent = nodes[r0_ix].parent().expect("r0 parent");
    let mut k = PaintKeep::default();
    k.inh = vec![Inh::default(); nodes.len()];
    k.inh_cold = vec![sp_a, sp_b];
    let mut inh_scratch = vec![Inh::default(); nodes.len()];
    inh_scratch[r0_parent].cold = 1;
    let mut inh_cold = vec![sp_a, sp_b];
    let mut last = (0u32, 0u32);
    // Matches `parent_cold` (`1`) -> reuses `1` without pushing.
    assert_eq!(
        shift::remap_kept_inh_cold_uncached(nodes, &inh_scratch, &mut inh_cold, &k, (r0_ix, r0_ix, r0_ix), 1, &mut last),
        1,
    );
    assert_eq!(inh_cold.len(), 2);
    // Matches `last` -> reuses `1` without pushing.
    assert_eq!(
        shift::remap_kept_inh_cold_uncached(nodes, &inh_scratch, &mut inh_cold, &k, (r0_ix, r0_ix, r1_ix), 1, &mut last),
        1,
    );
    assert_eq!(inh_cold.len(), 2);
    // Distinct from `parent_cold` with `snap_parent.is_some()` -> bypasses tail scan and pushes `3`.
    assert_eq!(
        shift::remap_kept_inh_cold_uncached(nodes, &inh_scratch, &mut inh_cold, &k, (r0_ix, r0_ix, r1_ix), 2, &mut last),
        3,
    );
    assert_eq!(inh_cold.len(), 3);
    assert!(inh_cold[2] == sp_b);
}

#[test]
fn remap_shift_origins_range_identity_prefix_skip_and_bits() {
    let a = [0.0_f32, -100.0, 0.0, -100.0];
    let b = [12.0_f32, -200.0, 12.0, -200.0];
    let c = [0.0_f32, -300.0, 0.0, -300.0];
    let d = [5.0_f32, -50.0, 5.0, -50.0];
    let neg_zero_a = [-0.0_f32, -100.0, 0.0, -100.0];
    let make_keep = |prev: Vec<[f32; 4]>, cur: Vec<[f32; 4]>, ids: &[u32]| -> PaintKeep {
        let mut k = PaintKeep::default();
        k.prev_shift_origins = prev;
        k.shift_origins = cur;
        k.shift = ids
            .iter()
            .map(|&origin_id| shift::ShiftRec {
                origin_id,
                ..shift::ShiftRec::default()
            })
            .collect();
        k
    };

    // 1. Empty `prev_shift_origins` is a no-op.
    let mut k = make_keep(Vec::new(), Vec::new(), &[0, 1]);
    k.remap_shift_origins_range(0, 2);
    assert_eq!(k.shift.iter().map(|s| s.origin_id).collect::<Vec<_>>(), vec![0, 1]);

    // 2. Full identity prefix (even when `shift_origins` is longer) leaves ids and table intact.
    let mut k = make_keep(vec![a, b], vec![a, b, d], &[0, 1, 2, 1, 0]);
    k.remap_shift_origins_range(0, 5);
    assert_eq!(k.shift.iter().map(|s| s.origin_id).collect::<Vec<_>>(), vec![0, 1, 2, 1, 0]);
    assert_eq!(k.shift_origins.len(), 3);

    // 3. Partial identity prefix (`[a]` matches, `[b]` != `[d]`): `0`/`1` skip, `2`/`3` intern.
    let mut k = make_keep(vec![a, b, c], vec![a, d], &[0, 1, 2, 3, 2]);
    k.remap_shift_origins_range(0, 5);
    assert_eq!(k.shift.iter().map(|s| s.origin_id).collect::<Vec<_>>(), vec![0, 1, 3, 4, 3]);
    assert_eq!(shift::resolve_shift_origin(&k.shift_origins, 3).map(f32::to_bits), b.map(f32::to_bits));
    assert_eq!(shift::resolve_shift_origin(&k.shift_origins, 4).map(f32::to_bits), c.map(f32::to_bits));

    // 4. Signed zero differs by `to_bits`, matching `intern_shift_origin`.
    let mut k = make_keep(vec![neg_zero_a], vec![a], &[1]);
    k.remap_shift_origins_range(0, 1);
    assert_eq!(k.shift[0].origin_id, 2);
    assert_eq!(shift::resolve_shift_origin(&k.shift_origins, 2).map(f32::to_bits), neg_zero_a.map(f32::to_bits));

    // 5. Reordered origins remap to existing slots without pushing.
    let mut k = make_keep(vec![a, b], vec![b, a], &[1, 2, 0]);
    k.remap_shift_origins_range(0, 3);
    assert_eq!(k.shift.iter().map(|s| s.origin_id).collect::<Vec<_>>(), vec![2, 1, 0]);
    assert_eq!(k.shift_origins.len(), 2);
}

#[test]
fn fold_child_into_matches_fold_into_parent_bit_for_bit() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(100.0, 100.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().key("c0").size(10.0, 10.0))
            .child(el().key("c1").size(10.0, 10.0))
            .child(el().key("c2").size(10.0, 10.0))
    }
    let mut rt = Runtime::new((), view, (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let nodes = &rt.core().tree.nodes;
    let vp = nodes.iter().position(|n| n.key.as_deref() == Some("vp")).unwrap();
    let cs = [
        nodes.iter().position(|n| n.key.as_deref() == Some("c0")).unwrap(),
        nodes.iter().position(|n| n.key.as_deref() == Some("c1")).unwrap(),
        nodes.iter().position(|n| n.key.as_deref() == Some("c2")).unwrap(),
    ];
    let mut base = vec![shift::ShiftRec::default(); nodes.len()];
    base[vp].flags = shift::SHIFT_VIS | shift::SHIFT_OFF;
    base[cs[0]] = shift::ShiftRec {
        bounds: [1.0, 2.0, 10.0, 20.0],
        cull: [0.0, 1.0, 11.0, 21.0],
        flags: shift::ANY_SEEN | shift::SHIFT_VIS | shift::SHIFT_OFF,
        extra_flags: shift::HAS_OWN_INH_HANDLE,
        ..shift::ShiftRec::default()
    };
    base[cs[1]] = shift::ShiftRec {
        bounds: [-3.0, 4.0, 8.0, 30.0],
        cull: [-4.0, 3.0, 9.0, 31.0],
        flags: shift::SHIFT_VIS | shift::INNER_CLIP,
        extra_flags: shift::HAS_TRUE_OUTLINE,
        ..shift::ShiftRec::default()
    };
    base[cs[2]] = shift::ShiftRec {
        bounds: [f32::NAN; 4],
        cull: [f32::NAN; 4],
        flags: shift::SHIFT_VIS | shift::SHIFT_OFF,
        ..shift::ShiftRec::default()
    };
    let mut recs = [PaintRec::default(); 3];
    recs[0].range_mask = RANGE_HITS;
    recs[2].set_sub_err(true);

    let mut ref_shift = base.clone();
    for (&ci, &rec) in cs.iter().zip(&recs) {
        shift::fold_into_parent(nodes, &mut ref_shift, rec, ci, vp);
    }

    let mut acc_shift = base;
    let p_node = &nodes[vp];
    let p_clips = shift::node_clips_hits(p_node);
    let mut acc = acc_shift[vp];
    for (&ci, &rec) in cs.iter().zip(&recs) {
        shift::fold_child_into(p_node, p_clips, &mut acc, rec, &mut acc_shift[ci]);
    }
    acc_shift[vp] = acc;

    for idx in 0..nodes.len() {
        let (a, b) = (acc_shift[idx], ref_shift[idx]);
        assert_eq!(a.bounds.map(f32::to_bits), b.bounds.map(f32::to_bits), "idx={idx} bounds");
        assert_eq!(a.cull.map(f32::to_bits), b.cull.map(f32::to_bits), "idx={idx} cull");
        assert_eq!(a.flags, b.flags, "idx={idx} flags");
        assert_eq!(a.extra_flags, b.extra_flags, "idx={idx} extra_flags");
        assert_eq!(a.contain, b.contain, "idx={idx} contain");
    }
    assert_ne!(acc_shift[vp].flags & shift::CLIP_HIT, 0);
    assert_ne!(acc_shift[vp].extra_flags & (shift::HAS_OWN_INH_HANDLE | shift::HAS_TRUE_OUTLINE), 0);
}
