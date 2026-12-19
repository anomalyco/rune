#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::{Color, Cx, El, Env, Runtime, TextStyle, col, memo, text};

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
    let row0_id = banked.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("row-0")).expect("row-0").id;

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

    let row0_idx = banked.core().tree.nodes.iter().position(|n| n.id == row0_id).expect("row-0 back");
    let k = banked.core().paint.keep.or_init();
    assert!(k.last_swapped_from_bank());
    assert_eq!(k.scan_flags[row0_idx] & SCAN_MOVED, 0, "matching BankStamp must not be kept SCAN_MOVED from outgoing k.moved");
}

#[test]
fn paint_bank_invalidates_changed_settled_hover_scale_and_group_lit() {
    use crate::runtime::motion::props::{P_GROUP_LIT, P_HOVER_SCALE};
    use crate::Anim;
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(s: &TabState, _: &mut Cx<TabState>) -> El {
        let style = TextStyle::new(12.0, 400.0);
        let active = s.active;
        let header = col()
            .key("hdr")
            .w(120.0)
            .h(20.0)
            .fill(Color::WHITE)
            .hover_group()
            .hover_scale(1.25)
            .child(
                col()
                    .key("hdr-lbl")
                    .w(40.0)
                    .h(12.0)
                    .fill(Color::BLACK)
                    .group_opacity(0.0, 1.0)
                    .group_motion(Anim::INSTANT, Anim::INSTANT),
            );
        let panel = memo(format!("bank-htab-{active}"), active, || {
            col().w_full().children((0..70).map(|i| {
                text(format!("t{active}-r{i}")).key(format!("r{i}")).w(100.0).h(12.0).font(style)
            }))
        });
        col().key("root").w_full().h_full().child(header).child(panel)
    }
    let env = Env::new(true, 1.0);
    let mut banked = Runtime::new(TabState { active: 0, pad: 0.0 }, view, (320.0, 480.0), env.clone());
    banked.set_paint_keep_strict(true);
    banked.set_paint_keep_copies(true);
    let mut fresh = Runtime::new(TabState { active: 0, pad: 0.0 }, view, (320.0, 480.0), env);
    fresh.core_mut().paint.keep.or_insert().off_once = true;

    banked.frame(0.0);
    fresh.frame(0.0);
    let hdr_id = banked.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("hdr")).expect("hdr").id;
    let lbl_id = banked.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("hdr-lbl")).expect("hdr-lbl").id;
    let f_hdr_id = fresh.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("hdr")).expect("hdr").id;
    let f_lbl_id = fresh.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("hdr-lbl")).expect("hdr-lbl").id;

    for rt in [&mut banked, &mut fresh] {
        rt.update(|s, tx| { s.active = 1; tx.instant(); });
    }
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    banked.frame(1.0 / 60.0);
    fresh.frame(1.0 / 60.0);

    // Set settled interaction props directly (no `n.epoch` bump, not animating) before swapping back to tab 0.
    banked.core_mut().scene.set(hdr_id, P_HOVER_SCALE, 1.25);
    banked.core_mut().scene.set(lbl_id, P_GROUP_LIT, 1.0);
    fresh.core_mut().scene.set(f_hdr_id, P_HOVER_SCALE, 1.25);
    fresh.core_mut().scene.set(f_lbl_id, P_GROUP_LIT, 1.0);
    for rt in [&mut banked, &mut fresh] {
        rt.update(|s, tx| { s.active = 0; tx.instant(); });
    }
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    banked.frame(2.0 / 60.0);
    fresh.frame(2.0 / 60.0);
    assert!(banked.core().paint.keep.or_init().last_swapped_from_bank());
    assert_eq!(inst_bytes(&banked), inst_bytes(&fresh), "changed settled hover_scale/group_lit must repaint on bank swap");
}
