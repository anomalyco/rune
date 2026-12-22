#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, Spring, TextStyle, col, memo, region, row, text};

#[derive(Clone)]
struct TabState {
    active: usize,
    pad: f32,
}

fn tab_view(s: &TabState, _: &mut Cx<TabState>) -> El {
    let style = TextStyle::new(12.0, 400.0);
    let active = s.active;
    let pad = s.pad;
    let unsnapped_sibling = col()
        .key("unsnapped-head")
        .w(10.0)
        .h(10.0)
        .pixel_snap(false)
        .child(col().key("unsnapped-child").child(text("u").font(style)));
    let panel = memo(format!("bank-tab-{active}"), active, || {
        col().w_full().gap(2.0).children((0..72).map(|i| {
            col()
                .key(format!("row-{i}"))
                .w(200.0)
                .h(20.0)
                .fill(if i % 2 == 0 { Color::WHITE } else { Color::BLACK })
                .child(
                    text(format!("tab {active} row {i} steady text line"))
                        .key(format!("txt-{i}"))
                        .w_full()
                        .font(style),
                )
        }))
    });
    col().key("root").w_full().h_full().padding(pad).child(unsnapped_sibling).child(panel)
}

fn inst_bytes(rt: &Runtime<TabState>) -> Vec<u8> {
    bytemuck::cast_slice::<Instance, u8>(&rt.core().instances).to_vec()
}

#[test]
fn paint_bank_reuses_parked_tabs_and_matches_fresh_and_suppresses_upload_prefix() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let env = Env::new(true, 1.0);
    let mut banked = Runtime::new(TabState { active: 0, pad: 4.0 }, tab_view, (320.0, 480.0), env.clone());
    banked.set_paint_keep_strict(true);
    banked.set_paint_keep_copies(true);
    let mut fresh = Runtime::new(TabState { active: 0, pad: 4.0 }, tab_view, (320.0, 480.0), env);
    fresh.core_mut().paint.keep.or_insert().off_once = true;

    let submit_baseline = |rt: &mut Runtime<TabState>| {
        let proof = rt.core().upload_prefix_proof(false).expect("expected UploadPrefixProof");
        let (paint, len) = (rt.core().paint_count(), rt.core().instances.len());
        rt.core_mut().note_upload_prefix_submitted(paint, Some(proof), len);
    };

    // Paint Tab 0, switch to Tab 1, switch back to Tab 0 (seeding a submitted GPU upload baseline
    // on each prior frame so upload-prefix certification would be eligible without the bank guard).
    banked.frame(0.0);
    fresh.frame(0.0);
    submit_baseline(&mut banked);
    assert_eq!(inst_bytes(&banked), inst_bytes(&fresh), "initial tab 0 parity");

    for (step, next_tab) in [(1, 1usize), (2, 0usize)] {
        for rt in [&mut banked, &mut fresh] {
            rt.update(|s, tx| {
                s.active = next_tab;
                tx.instant();
            });
        }
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        banked.frame(f64::from(step) / 60.0);
        fresh.frame(f64::from(step) / 60.0);
        assert_eq!(inst_bytes(&banked), inst_bytes(&fresh), "step {step} tab {next_tab} parity");
        if step == 1 {
            submit_baseline(&mut banked);
        }
    }

    let k = banked.core().paint.keep.or_init();
    assert!(k.last_swapped_from_bank(), "switching back to tab 0 must swap from PaintBank");
    assert!(
        k.scan_flags.iter().all(|&f| (f & SCAN_LAYOUT_CAND) == 0),
        "bank-swapped frame must clear SCAN_LAYOUT_CAND to disable shifted reuse"
    );
    assert!(k.last_kept >= 60, "expected >= 60 copied nodes on tab 0 return, got {}", k.last_kept);
    assert!(k.bank_len() >= 1, "outgoing tab 1 must remain cached in PaintBank");
    let proof = banked.core().upload_prefix_proof(false).expect("expected UploadPrefixProof");
    assert_eq!(
        (proof.prefix_len, proof.suffix_len, proof.span_count),
        (0, 0, 0),
        "bank-swapped frame must not certify unchanged prefix/suffix/spans against the outgoing tab"
    );

    // `idle_rest` drops banked frames and clears retained byte accounting.
    banked.core_mut().paint.keep.or_insert().rest(0, 0, (0, 0), 0, true);
    let k = banked.core().paint.keep.or_init();
    assert_eq!(k.bank_len(), 0);
    assert_eq!(k.bank_frame_bytes(), 0);
}

#[test]
fn paint_bank_invalidates_changed_padding_and_insets_on_fixed_size_leaf() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let env = Env::new(true, 1.0);
    let mut banked = Runtime::new(TabState { active: 0, pad: 4.0 }, tab_view, (320.0, 480.0), env.clone());
    banked.set_paint_keep_strict(true);
    banked.set_paint_keep_copies(true);
    let mut fresh = Runtime::new(TabState { active: 0, pad: 4.0 }, tab_view, (320.0, 480.0), env);

    banked.frame(0.0);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(0.0);

    // Switch to Tab 1.
    for rt in [&mut banked, &mut fresh] {
        rt.update(|s, tx| {
            s.active = 1;
            tx.instant();
        });
    }
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    banked.frame(1.0 / 60.0);
    fresh.frame(1.0 / 60.0);

    // Change root padding while switching back to Tab 0 so every parked child shifts/relayouts.
    for rt in [&mut banked, &mut fresh] {
        rt.update(|s, tx| {
            s.active = 0;
            s.pad = 16.0;
            tx.instant();
        });
    }
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    banked.frame(2.0 / 60.0);
    fresh.frame(2.0 / 60.0);
    assert!(
        banked.core().paint.keep.or_init().last_swapped_from_bank(),
        "returning to tab 0 with changed padding must still exercise the bank-swap path"
    );
    assert!(
        banked.core().paint.keep.or_init().scan_flags.iter().all(|&f| (f & SCAN_LAYOUT_CAND) == 0),
        "translated bank-swapped frame must not retain SCAN_LAYOUT_CAND"
    );
    assert_eq!(
        inst_bytes(&banked),
        inst_bytes(&fresh),
        "changed padding while parked must repaint to match fresh paint bit-for-bit"
    );
}

#[test]
fn paint_bank_clears_on_invalidate_and_rejects_oversized_frame() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let env = Env::new(true, 1.0);
    let mut rt = Runtime::new(TabState { active: 0, pad: 4.0 }, tab_view, (320.0, 480.0), env);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.active = 1;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.core().paint.keep.or_init().bank_len() >= 1);

    // Explicit `invalidate()` clears banked snapshots on the next paint.
    rt.core_mut().paint.keep.or_insert().off_once = true;
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.core().paint.keep.or_init().bank_len(), 0);
    assert_eq!(rt.core().paint.keep.or_init().bank_frame_bytes(), 0);

    // Oversized outgoing instance stream (> 8 MiB) must be rejected before caching.
    let min_instances = (9 << 20) / std::mem::size_of::<Instance>() + 1;
    rt.core_mut().instances = vec![bytemuck::Zeroable::zeroed(); min_instances];
    rt.update(|s, tx| {
        s.active = 0;
        tx.instant();
    });
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.core().paint.keep.or_init().bank_len(), 0);
    assert_eq!(rt.core().paint.keep.or_init().bank_frame_bytes(), 0);
}

#[test]
fn paint_bank_ignores_outgoing_frame_moved_when_stamp_matches() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let env = Env::new(true, 1.0);
    let mut banked = Runtime::new(TabState { active: 0, pad: 4.0 }, tab_view, (320.0, 480.0), env.clone());
    banked.set_paint_keep_strict(true);
    banked.set_paint_keep_copies(true);
    let mut fresh = Runtime::new(TabState { active: 0, pad: 4.0 }, tab_view, (320.0, 480.0), env);
    fresh.core_mut().paint.keep.or_insert().off_once = true;

    banked.frame(0.0);
    fresh.frame(0.0);
    let row0_id = banked.core().tree.iter_nodes().find(|n| n.key.as_deref() == Some("row-0")).expect("row-0").id;

    for (step, next_tab) in [(1, 1usize), (2, 0usize)] {
        for rt in [&mut banked, &mut fresh] {
            rt.update(|s, tx| { s.active = next_tab; tx.instant(); });
        }
        if step == 2 {
            // Simulate outgoing-frame `scene.paint_changed()` marking the returning tab's node moved.
            banked.core_mut().paint.record_moved([row0_id]);
        }
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        banked.frame(f64::from(step) / 60.0);
        fresh.frame(f64::from(step) / 60.0);
        assert_eq!(inst_bytes(&banked), inst_bytes(&fresh), "step {step} parity");
    }

    let row0_idx = banked.core().tree.find_slot(|n| n.id == row0_id).expect("row-0 back");
    let k = banked.core().paint.keep.or_init();
    assert!(k.last_swapped_from_bank());
    assert_eq!(k.scan_flags[row0_idx] & SCAN_MOVED, 0, "matching BankStamp must not be kept SCAN_MOVED from outgoing k.moved");
}

fn header_tab_view(s: &TabState, header: El) -> El {
    let style = TextStyle::new(12.0, 400.0);
    let active = s.active;
    let panel = memo(format!("bank-ptab-{active}"), active, || {
        col().w_full().children((0..70).map(|i| {
            text(format!("t{active}-r{i}")).key(format!("r{i}")).w(100.0).h(12.0).font(style)
        }))
    });
    col().key("root").w_full().h_full().child(header).child(panel)
}

fn run_settled_prop_bank_invalidation(
    view: fn(&TabState, &mut Cx<TabState>) -> El,
    target_key: &str,
    hover_pt: Option<(f32, f32)>,
    seed: impl Fn(&mut rune_motion::Scene, &crate::runtime::types::TreeState, NodeId),
    mutate: impl Fn(&mut rune_motion::Scene, NodeId),
    check_value: impl Fn(&rune_motion::Scene, NodeId),
    check_instances: bool,
) {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let env = Env::new(true, 1.0);
    let mut banked = Runtime::new(TabState { active: 0, pad: 0.0 }, view, (320.0, 480.0), env.clone());
    banked.set_paint_keep_strict(true);
    banked.set_paint_keep_copies(true);
    let mut fresh = Runtime::new(TabState { active: 0, pad: 0.0 }, view, (320.0, 480.0), env);
    fresh.core_mut().paint.keep.or_insert().off_once = true;

    banked.frame(0.0);
    fresh.frame(0.0);
    let b_id = banked.core().tree.iter_nodes().find(|n| n.key.as_deref() == Some(target_key)).expect("banked target").id;
    let f_id = fresh.core().tree.iter_nodes().find(|n| n.key.as_deref() == Some(target_key)).expect("fresh target").id;

    // Warm the initial tab-0 bank entry with an equivalent settled track so the node is already
    // promoted (`Presented::flags` identical before and after the swap); only the track value changes.
    {
        let c = banked.core_mut();
        seed(&mut c.scene, &c.tree, b_id);
    }
    {
        let c = fresh.core_mut();
        seed(&mut c.scene, &c.tree, f_id);
    }
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    banked.frame(1.0 / 60.0);
    fresh.frame(1.0 / 60.0);
    let b_node = banked.core().tree.iter_nodes().find(|n| n.id == b_id).expect("seeded target");
    let epoch0 = b_node.epoch;
    banked.core_mut().ensure_scene_mounted_id(b_id);
    fresh.core_mut().ensure_scene_mounted_id(f_id);
    let flags0 = banked.core().scene_presented(b_id).expect("seeded presented").flags;
    assert!(!banked.core().scene.store().is_node_animating(b_id), "{target_key}: seed must be settled");

    for rt in [&mut banked, &mut fresh] {
        rt.update(|s, tx| { s.active = 1; tx.instant(); });
    }
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    banked.frame(2.0 / 60.0);
    fresh.frame(2.0 / 60.0);

    if let Some((x, y)) = hover_pt {
        banked.pointer_move(x, y);
        fresh.pointer_move(x, y);
    }
    mutate(&mut banked.core_mut().scene, b_id);
    mutate(&mut fresh.core_mut().scene, f_id);
    for rt in [&mut banked, &mut fresh] {
        rt.update(|s, tx| { s.active = 0; tx.instant(); });
    }
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    banked.frame(3.0 / 60.0);
    fresh.frame(3.0 / 60.0);

    let b_idx = banked.core().tree.find_slot(|n| n.id == b_id).expect("target back");
    assert_eq!(banked.core().tree.node(b_idx).epoch, epoch0, "{target_key}: epoch must stay stable");
    assert_eq!(
        banked.core().scene_presented(b_id).expect("returned presented").flags,
        flags0,
        "{target_key}: Presented::flags must stay equal so invalidation relies on track fingerprint"
    );
    assert!(!banked.core().scene.store().is_node_animating(b_id), "{target_key}: must remain settled");
    check_value(&banked.core().scene, b_id);
    let k = banked.core().paint.keep.or_init();
    assert!(k.last_swapped_from_bank(), "{target_key}: expected bank swap");
    assert_eq!(k.scan_flags[b_idx] & SCAN_MOVED, SCAN_MOVED, "{target_key}: must be marked SCAN_MOVED");
    if check_instances {
        assert_eq!(inst_bytes(&banked), inst_bytes(&fresh), "{target_key}: must match fresh");
    }
}

#[test]
fn paint_bank_invalidates_changed_settled_hover_scale() {
    use crate::runtime::motion::props::{P_HOVER, P_HOVER_SCALE};
    use crate::Anim;
    fn view(s: &TabState, _: &mut Cx<TabState>) -> El {
        header_tab_view(
            s,
            col().key("hdr").w(120.0).h(20.0).fill(Color::WHITE).hover_scale(1.25).hover_motion(Anim::INSTANT, Anim::INSTANT).on_press(|_: &mut TabState| {}),
        )
    }
    run_settled_prop_bank_invalidation(
        view,
        "hdr",
        Some((10.0, 10.0)),
        |s, _, id| { s.set(id, P_HOVER_SCALE, 1.0); },
        |s, id| { s.set(id, P_HOVER_SCALE, 1.25); },
        |s, id| {
            assert!(!s.store().has(id, P_HOVER), "P_HOVER must remain absent so only P_HOVER_SCALE is tested");
            assert_eq!(s.get(id, P_HOVER_SCALE), Some(1.25));
        },
        true,
    );
}

#[test]
fn paint_bank_invalidates_changed_settled_group_lit() {
    use crate::runtime::motion::props::{P_GROUP_LIT, P_HOVER};
    use crate::Anim;
    fn view(s: &TabState, _: &mut Cx<TabState>) -> El {
        header_tab_view(s, col().key("grp").w(120.0).h(20.0).hover_group().hover_motion(Anim::INSTANT, Anim::INSTANT).child(
            col().key("lbl").w(40.0).h(12.0).fill(Color::BLACK).group_opacity(0.0, 1.0).group_motion(Anim::INSTANT, Anim::INSTANT),
        ))
    }
    run_settled_prop_bank_invalidation(
        view,
        "lbl",
        Some((10.0, 6.0)),
        |s, tree, id| {
            // Also promote `grp` before banking so hovering it on return does not flip `lbl`'s `ANCESTOR_ANIMATED` flag.
            let grp_id = tree.iter_nodes().find(|n| n.key.as_deref() == Some("grp")).expect("grp").id;
            s.set(grp_id, P_HOVER, 0.0);
            s.set(id, P_GROUP_LIT, 0.0);
        },
        |s, id| { s.set(id, P_GROUP_LIT, 1.0); },
        |s, id| assert_eq!(s.get(id, P_GROUP_LIT), Some(1.0)),
        true,
    );
}

#[test]
fn paint_bank_invalidates_changed_settled_group_rest_without_group_fade() {
    use crate::runtime::motion::props::P_GROUP_REST;
    fn view(s: &TabState, _: &mut Cx<TabState>) -> El {
        header_tab_view(s, col().key("grp").w(120.0).h(20.0).hover_group().child(
            col().key("lbl").w(40.0).h(12.0).fill(Color::BLACK).group_opacity(0.0, 1.0),
        ))
    }
    run_settled_prop_bank_invalidation(
        view,
        "lbl",
        None,
        |s, _, id| { s.set(id, P_GROUP_REST, 0.25); },
        |s, id| { s.set(id, P_GROUP_REST, 0.5); },
        |s, id| assert_eq!(s.get(id, P_GROUP_REST), Some(0.5)),
        true,
    );
    // NaN bit pattern `u32::MAX` must also invalidate rather than colliding with an absent track.
    run_settled_prop_bank_invalidation(
        view,
        "lbl",
        None,
        |s, _, id| { s.set(id, P_GROUP_REST, 0.25); },
        |s, id| { s.set(id, P_GROUP_REST, f32::from_bits(u32::MAX)); },
        |s, id| assert_eq!(s.get(id, P_GROUP_REST).map(f32::to_bits), Some(u32::MAX)),
        false,
    );
}

#[test]
fn paint_bank_invalidates_changed_settled_dash_phase() {
    use crate::runtime::motion::props::P_DASH_PHASE;
    fn view(s: &TabState, _: &mut Cx<TabState>) -> El {
        header_tab_view(s, col().key("dash").w(120.0).h(20.0).border(2.0, Color::WHITE).border_dash(4.0, 2.0))
    }
    run_settled_prop_bank_invalidation(
        view,
        "dash",
        None,
        |s, _, id| { s.set(id, P_DASH_PHASE, 0.5); },
        |s, id| { s.set(id, P_DASH_PHASE, 3.0); },
        |s, id| assert_eq!(s.get(id, P_DASH_PHASE), Some(3.0)),
        true,
    );
}

#[test]
fn paint_bank_incremental_stamps_reuse_unchanged_spans_and_match_oracle() {
    #[derive(Clone)]
    struct EditState {
        count: usize,
        pad: f32,
        snap_off_list: bool,
    }
    fn rows(prefix: &'static str, style: TextStyle) -> El {
        col().key(prefix).w(200.0).children((0..40).map(|i| {
            col().key(format!("{prefix}-row-{i}")).w(200.0).h(16.0).child(
                text(format!("{prefix} row {i}"))
                    .key(format!("{prefix}-txt-{i}"))
                    .w(200.0)
                    .h(16.0)
                    .font(style),
            )
        }))
    }
    fn view(s: &EditState, _: &mut Cx<EditState>) -> El {
        let style = TextStyle::new(12.0, 400.0);
        let list = col()
            .key("list")
            .w(200.0)
            .pixel_snap(!s.snap_off_list)
            .child(text(format!("count {}", s.count)).key("hdr").w(120.0).h(20.0).font(style))
            .child(rows("a", style))
            .child(rows("b", style));
        col().key("root").w_full().h_full().padding(s.pad).child(list)
    }

    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let mut rt = Runtime::new(
        EditState { count: 0, pad: 4.0, snap_off_list: false },
        view,
        (320.0, 1400.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    let enabled = cfg!(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")));

    // Frame 0: cold initial capture.
    rt.frame(0.0);
    let n = rt.core().tree.live_len();
    assert!(n >= 164);

    // Frame 1: single fixed-size header leaf edits; both sibling lists copy incrementally.
    rt.update(|s, tx| { s.count = 1; tx.instant(); });
    rt.frame(1.0 / 60.0);
    if enabled {
        let k = rt.core().paint.keep.or_init();
        assert!(!k.last_swapped_from_bank());
        assert!(k.bank_last_copied_stamps() >= 160, "copied={}", k.bank_last_copied_stamps());
        assert!(k.bank_last_recomputed_stamps() <= 8, "recomputed={}", k.bank_last_recomputed_stamps());
        assert_eq!(k.bank_last_copied_stamps() + k.bank_last_recomputed_stamps(), n);
    }

    // Frame 2: toggle enclosing parent to `snap_off` (debug oracle verifies exact transition).
    rt.update(|s, tx| { s.snap_off_list = true; tx.instant(); });
    rt.frame(2.0 / 60.0);

    // Frame 3: edit header while parent is off `origin_stack` (exercises `BankStamp::NONE` fast-fill).
    rt.update(|s, tx| { s.count = 2; tx.instant(); });
    rt.frame(3.0 / 60.0);
    if enabled {
        let k = rt.core().paint.keep.or_init();
        assert!(k.bank_last_copied_stamps() >= 160, "copied={}", k.bank_last_copied_stamps());
        assert_eq!(k.bank_last_copied_stamps() + k.bank_last_recomputed_stamps(), n);
    }

    // Frame 4: restore snapping on parent; Frame 5: change root padding (`SCAN_MOVED` ancestor).
    rt.update(|s, tx| { s.snap_off_list = false; tx.instant(); });
    rt.frame(4.0 / 60.0);
    rt.update(|s, tx| { s.pad = 12.0; tx.instant(); });
    rt.frame(5.0 / 60.0);

    // Frame 6: `rest` invalidates the stamp guard so the next frame captures all nodes cleanly.
    rt.core_mut().paint.keep.or_insert().rest(0, 0, (0, 0), 0, true);
    rt.update(|s, tx| { s.count = 3; tx.instant(); });
    rt.frame(6.0 / 60.0);
    if enabled {
        let k = rt.core().paint.keep.or_init();
        assert_eq!(k.bank_last_copied_stamps(), 0);
        assert_eq!(k.bank_last_recomputed_stamps(), n);
    }

    // Frame 7: incremental reuse resumes on the following steady edit.
    rt.update(|s, tx| { s.count = 4; tx.instant(); });
    rt.frame(7.0 / 60.0);
    if enabled {
        let k = rt.core().paint.keep.or_init();
        assert!(k.bank_last_copied_stamps() >= 160, "copied={}", k.bank_last_copied_stamps());
        assert!(k.bank_last_recomputed_stamps() <= 8, "recomputed={}", k.bank_last_recomputed_stamps());
    }

    // Frame 8: direct `scene.store_mut().tick()` (even with unchanged track count/remove gen)
    // bumps `store_mut_gen` and forces a clean full capture.
    rt.core_mut().scene.store_mut().tick();
    rt.update(|s, tx| { s.count = 5; tx.instant(); });
    rt.frame(8.0 / 60.0);
    if enabled {
        let k = rt.core().paint.keep.or_init();
        assert_eq!(k.bank_last_copied_stamps(), 0);
        assert_eq!(k.bank_last_recomputed_stamps(), n);
    }
}

#[test]
fn paint_bank_skips_capture_when_spatial_nodes_enabled_and_reuses_shifted_spans_when_off() {
    // Non-spatial tree with `spatial_nodes_enabled() == true`: `keep_end` matches `keep_begin`
    // and skips capturing unread `BankStamp` entries.
    {
        let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(true);
        let mut rt = Runtime::new(TabState { active: 0, pad: 4.0 }, tab_view, (320.0, 480.0), Env::new(true, 1.0));
        rt.set_paint_keep_strict(true);
        rt.set_paint_keep_copies(true);
        rt.frame(0.0);
        assert!(!rt.core().paint.spatial.is_active_entries());
        let k = rt.core().paint.keep.or_init();
        assert_eq!((k.bank_len(), k.bank_last_copied_stamps(), k.bank_last_recomputed_stamps()), (0, 0, 0));
        rt.update(|s, tx| { s.active = 1; tx.instant(); });
        rt.frame(1.0 / 60.0);
        let k = rt.core().paint.keep.or_init();
        assert!(!k.last_swapped_from_bank());
        assert_eq!((k.bank_len(), k.bank_last_copied_stamps(), k.bank_last_recomputed_stamps()), (0, 0, 0));
    }

    // With spatial nodes disabled, non-rebased shifted scroll copies record kept spans so
    // incremental `BankStamp` capture reuses them (verified against `capture_all` in debug).
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn scroll_view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(12.0, 400.0);
        col().key("vp").size(320.0, 480.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col().w(240.0).children((0..72).map(|i| {
                col().key(format!("s-{i}")).w(240.0).h(20.0).child(text(format!("row {i}")).w(200.0).h(20.0).font(style))
            })),
        )
    }
    let mut rt = Runtime::new((), scroll_view, (320.0, 480.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    let n = rt.core().tree.live_len();
    rt.update_if(|_, tx| { tx.scroll_to_instant("vp", 0.0, 20.0); false });
    for _ in 0..4 { rt.frame(1.0 / 60.0); }
    let enabled = cfg!(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")));
    let mut max_copied = 0usize;
    for y in [40.0f32, 60.0, 80.0] {
        rt.update_if(|_, tx| { tx.scroll_to_instant("vp", 0.0, y); false });
        rt.frame(1.0 / 60.0);
        if enabled {
            let k = rt.core().paint.keep.or_init();
            assert_eq!(k.bank_last_copied_stamps() + k.bank_last_recomputed_stamps(), n);
            max_copied = max_copied.max(k.bank_last_copied_stamps());
        }
    }
    if enabled {
        assert!(max_copied >= 60, "expected shifted scroll spans to reuse BankStamps, max_copied={max_copied}");
    }
}

#[test]
fn parked_region_and_memo_view_switch_clears_dead_keep_slots_and_matches_fresh() {
    #[derive(Clone, Copy)]
    struct ViewState {
        second: bool,
        long_second: bool,
        count: usize,
        use_memo: bool,
    }

    fn view(s: &ViewState, _: &mut Cx<ViewState>) -> El {
        let style = TextStyle::new(12.0, 400.0);
        let root = col()
            .key("root")
            .w_full()
            .h_full()
            .motion(Spring::NONE)
            .child(text(format!("count {}", s.count)).key("count").font(style));
        if s.second {
            return if s.long_second {
                root.child(col().key("long").children((0..90).map(|i| {
                    row()
                        .key(format!("other-{i}"))
                        .child(text(format!("Other {i}")).font(style))
                })))
            } else {
                root.child(text("second").key("second").font(style))
            };
        }
        let build_list = || {
            col().children((0..40).map(|i| {
                row().children([
                    text(format!("Item {i}")).font(style),
                    text("subtitle").font(style),
                ])
            }))
        };
        if s.use_memo {
            root.child(memo("list-memo", 1u32, build_list))
        } else {
            root.child(region("list-region", build_list))
        }
    }

    let bytes = |rt: &Runtime<ViewState>| -> Vec<u8> {
        bytemuck::cast_slice::<Instance, u8>(&rt.core().instances).to_vec()
    };

    let step = |rt: &mut Runtime<ViewState>, fresh: &mut Runtime<ViewState>, t: f64, next: ViewState| {
        for r in [&mut *rt, &mut *fresh] {
            r.update(|s, tx| {
                *s = next;
                tx.instant();
            });
        }
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        rt.frame(t);
        fresh.frame(t);
    };

    let assert_dead_cleared = |rt: &Runtime<ViewState>, label: &str| {
        let tree = &rt.core().tree;
        let k = rt.core().paint.keep.or_init();
        for s in 0..tree.slot_cap() {
            if !tree.is_alive(s) {
                let r = k.recs[s];
                let sr = k.shift[s];
                assert_eq!(
                    (r.id, r.inst_start, r.inst_len, r.extra_base_and_slot, r.range_mask, r.flags),
                    (NodeId(u64::MAX), 0, 0, EXTRA_NONE, 0, 0),
                    "{label}: dead/parked slot {s} kept stale PaintRec"
                );
                assert_eq!(
                    (sr.inh_base, sr.origin_id, sr.flags),
                    (0, 0, 0),
                    "{label}: dead/parked slot {s} kept stale ShiftRec"
                );
            }
        }
    };

    let cases = [
        // Bypass PaintBank so `keep_swap` -> `k.prev` is exercised directly for both short and long views.
        (true, false, false, 1usize, false),
        (true, false, false, 2, false),
        (true, false, true, 1, false),
        (true, false, true, 2, false),
        (true, false, true, 1, true),
        (true, true, false, 1, false),
        (true, true, true, 1, false),
        (true, true, true, 2, false),
        // Also cover PaintBank-enabled path when switching to a tiny view below `MIN_BANK_NODES`.
        (false, false, false, 1, false),
        (false, false, true, 2, false),
    ];

    for (spatial, use_memo, copies, parked_frames, long_second) in cases {
        let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(spatial);
        let label = format!("spatial={spatial} memo={use_memo} copies={copies} parked={parked_frames} long={long_second}");
        let env = Env::new(true, 1.0);
        let mut st = ViewState { second: false, long_second: false, count: 0, use_memo };
        let mut rt = Runtime::new(st, view, (320.0, 480.0), env.clone());
        rt.set_paint_keep_strict(true);
        rt.set_paint_keep_copies(copies);
        let mut fresh = Runtime::new(st, view, (320.0, 480.0), env);
        fresh.core_mut().paint.keep.or_insert().off_once = true;

        // Paint the list twice so both `recs` and `prev` hold the list's records before parking.
        rt.frame(0.0);
        fresh.frame(0.0);
        assert_eq!(bytes(&rt), bytes(&fresh), "{label}: frame 0 parity");

        st.count = 1;
        step(&mut rt, &mut fresh, 1.0 / 60.0, st);
        assert_eq!(bytes(&rt), bytes(&fresh), "{label}: frame 1 parity");
        assert!(rt.core().paint_count() >= 2, "{label}: expected two initial paints");

        // Switch away for `parked_frames` painted frames; every dead/parked slot must be cleared.
        let mut parked_slots = Vec::new();
        for p in 0..parked_frames {
            st.second = true;
            st.long_second = long_second;
            st.count += 1;
            let paints_before = rt.core().paint_count();
            step(&mut rt, &mut fresh, (p + 2) as f64 / 60.0, st);
            assert!(rt.core().paint_count() > paints_before, "{label}: parked frame {p} did not paint");
            assert_eq!(bytes(&rt), bytes(&fresh), "{label}: parked frame {p} parity");
            if p == 0 {
                let tree = &rt.core().tree;
                assert!(tree.live_len() < tree.slot_cap(), "{label}: expected sparse slots while parked");
                parked_slots = (0..tree.slot_cap()).filter(|&s| tree.is_parked(s)).collect();
                assert!(!parked_slots.is_empty(), "{label}: expected parked slots");
            }
            assert_dead_cleared(&rt, &label);
        }

        // Switch back: must neither panic nor replay stale pre-park records from `k.prev`.
        st.second = false;
        st.long_second = false;
        st.count += 1;
        step(&mut rt, &mut fresh, (parked_frames + 3) as f64 / 60.0, st);
        assert_eq!(bytes(&rt), bytes(&fresh), "{label}: return frame parity");
        let k = rt.core().paint.keep.or_init();
        if !k.last_swapped_from_bank() {
            for &s in &parked_slots {
                assert_eq!(
                    k.prev[s].id,
                    NodeId(u64::MAX),
                    "{label}: unparked slot {s} observed stale k.prev record"
                );
            }
        }
    }
}
