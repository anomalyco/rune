use crate::el::pool;
use crate::{Cx, El, Env, Runtime, col, row, text};

#[test]
fn plain_container_batches_reused_sibling_recycling_into_one_pool_borrow() {
    struct S {
        tick: u32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let dirty_label = format!("dirty-cell-payload-tick-{:04}", s.tick);
        col().key("root").size(400.0, 200.0).child(
            row().key("grid-row").w_full().h(28.0).children((0..32).map(|c| {
                if c == 17 {
                    row()
                        .key(format!("c{c}"))
                        .w(12.0)
                        .h(24.0)
                        .child(text(dirty_label.as_str()))
                } else {
                    row()
                        .key(format!("c{c}"))
                        .w(12.0)
                        .h(24.0)
                        .child(text("steady-cell-payload-beyond-inline-22b"))
                }
            })),
        )
    }

    pool::clear_pool();
    let mut rt = Runtime::new(S { tick: 0 }, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.tick = 1;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);

    pool::reset_pool_park_borrows();
    super::super::reset_plain_slot_reuse_hits();
    rt.update(|s, tx| {
        s.tick = 2;
        tx.instant();
    });
    rt.frame(2.0 / 60.0);

    assert_eq!(super::super::plain_slot_reuse_hits(), 31);
    assert!(
        pool::pool_park_borrows() <= 6,
        "expected batched container recycle instead of 31 per-sibling borrows, got {}",
        pool::pool_park_borrows()
    );
}
#[test]
fn keyed_plain_reuse_resyncs_cursor_after_head_churn_and_swap() {
    use crate::runtime::commit::flatten::plain_reuse::{
        plain_slot_reuse_hits, reset_plain_slot_reuse_hits,
    };

    #[derive(Clone)]
    struct Item {
        key: String,
        label: String,
    }
    struct S {
        items: Vec<Item>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("root").w_full().children(s.items.iter().map(|it| {
            row()
                .key(it.key.as_str())
                .w_full()
                .h(24.0)
                .child(text(it.label.as_str()))
                .child(text("tag"))
        }))
    }

    let items: Vec<Item> = (0..32)
        .map(|i| Item {
            key: format!("c-{i}"),
            label: format!("row-{i}"),
        })
        .collect();
    let mut rt = Runtime::new(S { items }, view, (400.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);

    reset_plain_slot_reuse_hits();
    rt.update(|s, tx| {
        s.items.remove(3);
        s.items.insert(
            1,
            Item {
                key: "c-new".into(),
                label: "inserted".into(),
            },
        );
        s.items.swap(0, 5);
        s.items[2].label = "mutated".into();
        tx.instant();
    });
    rt.frame(1.0 / 60.0);

    // Of 32 rows, only 1 is inserted and 1 is mutated (1 unchanged child); the remaining 30
    // unchanged rows (including swapped head rows and all 26 trailing rows) must hit plain_reuse.
    let hits = plain_slot_reuse_hits();
    assert!(
        hits >= 29,
        "expected cursor resync to plain-reuse unchanged head/trailing rows, got {hits} hits"
    );

    // Verify exact layout parity against a fresh runtime with the same final state.
    let fresh_items = rt.state.items.clone();
    let mut fresh = Runtime::new(S { items: fresh_items }, view, (400.0, 800.0), Env::new(true, 1.0));
    fresh.frame(0.0);
    assert_eq!(rt.core().tree.live_len(), fresh.core().tree.live_len());
    for ((ia, a), (ib, b)) in rt.core().tree.walk_nodes().zip(fresh.core().tree.walk_nodes()) {
        assert_eq!(a.path, b.path);
        assert_eq!(rt.core().node_local_of(a), fresh.core().node_local_of(b), "local mismatch at {}", a.path);
        assert_eq!(rt.core().node_target(ia), fresh.core().node_target(ib), "target mismatch at {}", a.path);
    }
}
#[test]
fn unchanged_deferred_offscreen_text_preserves_plain_reuse_proof() {
    use super::super::{plain_slot_reuse_hits, reset_plain_slot_reuse_hits};

    const ROWS: usize = 96;
    struct S {
        hdr_tick: u32,
        row_tick: u32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("root").w_full().h_full().child(
            col()
                .key("vp")
                .w_full()
                .grow(1.0)
                .scroll(crate::ScrollSpec::default())
                .child(col().key("list").w_full().children((0..ROWS).map(|i| {
                    let lbl = if i == 0 {
                        format!("hdr-{}", s.hdr_tick)
                    } else {
                        format!("row-{i:03}")
                    };
                    row()
                        .key(format!("r{i}"))
                        .w_full()
                        .h(32.0)
                        .child(text(lbl))
                        .child(text(format!("rev-{}", s.row_tick)))
                }))),
        )
    }

    let mut rt = Runtime::new(
        S {
            hdr_tick: 0,
            row_tick: 0,
        },
        view,
        (600.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Commit 1: mutate offscreen row text so `defer_shape_at_scale` skips shape_key hashing.
    rt.update(|s, tx| {
        s.row_tick = 1;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);

    // Commit 2: rebuild with offscreen rows UNCHANGED (only header row 0 mutates). All offscreen
    // deferred rows with un-keyed shapes must still hit `plain_reuse` cleanly.
    reset_plain_slot_reuse_hits();
    rt.update(|s, tx| {
        s.hdr_tick = 1;
        tx.instant();
    });
    rt.frame(2.0 / 60.0);

    assert!(
        plain_slot_reuse_hits() >= 90,
        "unchanged deferred rows must hit plain_reuse even with deferred shape_key (got {} hits)",
        plain_slot_reuse_hits()
    );
}

fn assert_instances_parity<S: 'static>(rt: &Runtime<S>, fresh: &Runtime<S>, label: &str) {
    assert_eq!(rt.paint_keep_mismatches(), 0, "{label}: paint_keep_mismatches");
    let (ia_slice, ib_slice) = (rt.instances(), fresh.instances());
    assert_eq!(ia_slice.len(), ib_slice.len(), "{label}: instance count mismatch");
    for (idx, (ia, ib)) in ia_slice.iter().zip(ib_slice).enumerate() {
        assert_eq!(ia.rect.map(f32::to_bits), ib.rect.map(f32::to_bits), "{label}[{idx}].rect");
        assert_eq!(ia.radii.map(f32::to_bits), ib.radii.map(f32::to_bits), "{label}[{idx}].radii");
        assert_eq!(ia.fill.map(f32::to_bits), ib.fill.map(f32::to_bits), "{label}[{idx}].fill");
        assert_eq!(
            ia.border.map(f32::to_bits),
            ib.border.map(f32::to_bits),
            "{label}[{idx}].border"
        );
        assert_eq!(
            ia.params.map(f32::to_bits),
            ib.params.map(f32::to_bits),
            "{label}[{idx}].params"
        );
        if ia.kind() == Some(crate::render::Kind::Glyph) && ia.radii[3] == 0.0 {
            assert_eq!(
                [ia.uv[2], ia.uv[3]].map(f32::to_bits),
                [ib.uv[2], ib.uv[3]].map(f32::to_bits),
                "{label}[{idx}].uv[2..4]"
            );
        } else {
            assert_eq!(ia.uv.map(f32::to_bits), ib.uv.map(f32::to_bits), "{label}[{idx}].uv");
        }
        assert_eq!(ia.clip.map(f32::to_bits), ib.clip.map(f32::to_bits), "{label}[{idx}].clip");
        assert_eq!(ia.fade, ib.fade, "{label}[{idx}].fade");
    }
}

fn assert_plain_parity<S: 'static>(rt: &Runtime<S>, fresh: &Runtime<S>, label: &str) {
    assert_instances_parity(rt, fresh, label);
    assert_eq!(rt.a11y_json(), fresh.a11y_json(), "{label}: a11y_json mismatch");
    let (a, b) = (rt.core(), fresh.core());
    assert_eq!(a.tree.live_len(), b.tree.live_len(), "{label}: node count mismatch");
    for (idx, ((ia, na), (ib, nb))) in a.tree.walk_nodes().zip(b.tree.walk_nodes()).enumerate() {
        assert_eq!(na.path, nb.path, "{label}: path mismatch at {idx}");
        let (la, lb) = (a.node_local(ia), b.node_local(ib));
        assert_eq!(la.x.to_bits(), lb.x.to_bits(), "{label}: local.x at {}", na.path);
        assert_eq!(la.y.to_bits(), lb.y.to_bits(), "{label}: local.y at {}", na.path);
        assert_eq!(la.w.to_bits(), lb.w.to_bits(), "{label}: local.w at {}", na.path);
        assert_eq!(la.h.to_bits(), lb.h.to_bits(), "{label}: local.h at {}", na.path);
        assert_eq!(
            a.node_target(ia).map(f32::to_bits),
            b.node_target(ib).map(f32::to_bits),
            "{label}: target at {}",
            na.path
        );
        assert_eq!(
            a.node_inset(na).map(f32::to_bits),
            b.node_inset(nb).map(f32::to_bits),
            "{label}: inset at {}",
            na.path
        );
    }
    assert_eq!(a.hit.hits.len(), b.hit.hits.len(), "{label}: hit len mismatch");
    for (idx, ((ida, ra), (idb, rb))) in a.hit.hits.iter().zip(&b.hit.hits).enumerate() {
        let pa = a.tree.node_index.get(ida).map(|&i| a.tree.node(i).path.as_str());
        let pb = b.tree.node_index.get(idb).map(|&i| b.tree.node(i).path.as_str());
        assert_eq!(pa, pb, "{label}: hit path at {idx}");
        assert_eq!(ra.map(f32::to_bits), rb.map(f32::to_bits), "{label}: hit rect at {idx}");
    }
}

#[test]
fn shared_handlers_reuse_coalesce_and_reject_capturing_closures() {
    use super::super::{plain_slot_reuse_hits, reset_plain_slot_reuse_hits};
    use crate::{Color, LayoutHandler, TxHandler, el};

    #[derive(Clone)]
    struct S {
        tick: u32,
        pad_left: f32,
        press_version: usize,
        press_count: u32,
        hover_count: u32,
        drawn_count: u32,
        last_captured: usize,
        on_press: TxHandler,
        on_hover: TxHandler,
        on_drawn: LayoutHandler,
    }

    const FILL: Color = Color { r: 0.2, g: 0.35, b: 0.6, a: 1.0 };

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let ver = s.press_version;
        row()
            .key("root")
            .size(320.0, 120.0)
            .pl(s.pad_left)
            .children((0..4).map(|i| {
                el().key(format!("b-{i}"))
                    .size(40.0, 24.0)
                    .fill(FILL)
                    .on_press(s.on_press.clone())
                    .on_hover_handler(s.on_hover.clone())
                    .on_drawn_layout_handler(s.on_drawn.clone())
            }))
            .child(
                el().key("cap")
                    .size(40.0, 24.0)
                    .fill(FILL)
                    .on_press(move |st: &mut S| st.last_captured = ver),
            )
            .child(text(format!("t{}", s.tick)).key("tick"))
    }

    let init = S {
        tick: 0,
        pad_left: 0.0,
        press_version: 1,
        press_count: 0,
        hover_count: 0,
        drawn_count: 0,
        last_captured: 0,
        on_press: TxHandler::new(|s: &mut S, _| s.press_count += 1),
        on_hover: TxHandler::new(|s: &mut S, _| s.hover_count += 1),
        on_drawn: LayoutHandler::new(|s: &mut S, _, _| s.drawn_count += 1),
    };
    let env = Env::new(true, 1.0);
    let mut rt = Runtime::new(init, view, (320.0, 120.0), env);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.drawn_count >= 4, "initial on_drawn_layout must fire");

    let idx_of = |rt: &Runtime<S>, k: &str| {
        rt.core().tree.find_slot(|n| n.key.as_deref() == Some(k)).unwrap()
    };
    let b_slots: Vec<usize> = (0..4).map(|i| idx_of(&rt, &format!("b-{i}"))).collect();
    let b0_idx = b_slots[0];
    let cap_idx = idx_of(&rt, "cap");
    let ptr_before = rt.core().tree.storage_ptr();

    // 1. Measure steady update: b-0..b-3 reuse in place out of CommitDelta; capturing `cap` misses.
    reset_plain_slot_reuse_hits();
    rt.update(|s, tx| {
        tx.instant();
        s.tick = 1;
        s.press_version = 42;
    });
    let tx = rt.transaction();
    let measured = rt.measure(&tx);
    assert_eq!(plain_slot_reuse_hits(), 4, "only the 4 shared-handler siblings should reuse");
    assert_eq!(rt.core().tree.storage_ptr(), ptr_before, "in-place plain reuse must keep storage_ptr");
    for &s in &b_slots {
        assert!(
            !measured.delta.updated.contains(&s) && !measured.delta.inserted.contains(&s),
            "reused shared-handler slot {s} must stay out of CommitDelta"
        );
    }
    assert!(
        measured.delta.updated.contains(&cap_idx) || measured.delta.inserted.contains(&cap_idx),
        "capturing closure node must rebuild into CommitDelta"
    );
    assert!(
        rt.core().tree.node(b0_idx)
            .handlers
            .get()
            .is_some_and(|h| h.on_press.is_some() && h.on_hover.is_some() && h.on_drawn_layout.is_some()),
        "in-place plain-reused node keeps handlers without moved stubs"
    );

    // 2. Roll back via discard_measured and confirm handlers remain intact.
    rt.core_mut().discard_measured(measured);
    assert!(rt.core().tree.iter_nodes().all(|n| !n.is_moved_stub()));
    assert!(
        rt.core().tree.node(b0_idx)
            .handlers
            .get()
            .is_some_and(|h| h.on_press.is_some() && h.on_hover.is_some() && h.on_drawn_layout.is_some()),
        "discard_measured must keep handlers intact on plain nodes"
    );

    // 3. Commit a real rebuild, check parity, and verify shared + updated capturing handlers fire.
    reset_plain_slot_reuse_hits();
    rt.update(|s, tx| {
        tx.instant();
        s.tick = 2;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(plain_slot_reuse_hits(), 4);
    assert_eq!(rt.core().tree.storage_ptr(), ptr_before);

    let mut fresh = Runtime::new(rt.state.clone(), view, (320.0, 120.0), env);
    fresh.frame(0.0);
    fresh.frame(1.0 / 60.0);
    assert_plain_parity(&rt, &fresh, "shared-handlers-coalesced");

    let b0_rect = rt.core().node_target(b0_idx);
    rt.pointer_move(b0_rect[0] + 10.0, b0_rect[1] + 10.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hover_count, 1, "reused on_hover handler must fire");
    rt.click("b-0");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.press_count, 1, "reused on_press handler must fire");
    rt.click("cap");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.last_captured, 42, "fresh capturing closure must fire updated value");

    // 4. Shifting parent padding keeps b-0..b-3 reused while firing carried on_drawn_layout.
    let drawn_before = rt.state.drawn_count;
    reset_plain_slot_reuse_hits();
    rt.update(|s, tx| {
        tx.instant();
        s.pad_left = 12.0;
        s.tick = 3;
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(plain_slot_reuse_hits() >= 4, "shifted siblings must still plain-reuse");
    assert!(rt.state.drawn_count > drawn_before, "carried on_drawn_layout must fire after shift");
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn modal_nodes_stay_excluded_including_cloned_templates() {
    use super::super::{plain_slot_reuse_hits, reset_plain_slot_reuse_hits};
    use crate::{TxHandler, el};

    #[derive(Clone)]
    struct S {
        tick: u32,
        dismiss: TxHandler,
        modal_template: El,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .key("root")
            .size(240.0, 200.0)
            .child(el().key("modal-fresh").size(80.0, 40.0).modal_handler(false, s.dismiss.clone()))
            .child(s.modal_template.clone())
            .child(el().key("plain-btn").size(80.0, 24.0).on_press(s.dismiss.clone()))
            .child(text(format!("t{}", s.tick)).key("tick"))
    }

    let dismiss = TxHandler::new(|_: &mut S, _| {});
    let modal_template =
        col().key("modal-cloned").size(80.0, 40.0).modal_handler(false, dismiss.clone());
    let env = Env::new(true, 1.0);
    let mut rt = Runtime::new(S { tick: 0, dismiss, modal_template }, view, (240.0, 200.0), env);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    let idx_of = |rt: &Runtime<S>, k: &str| {
        rt.core().tree.find_slot(|n| n.key.as_deref() == Some(k)).unwrap()
    };
    let fresh_idx = idx_of(&rt, "modal-fresh");
    let cloned_idx = idx_of(&rt, "modal-cloned");
    let plain_idx = idx_of(&rt, "plain-btn");
    let ptr_before = rt.core().tree.storage_ptr();

    reset_plain_slot_reuse_hits();
    rt.update(|s, tx| {
        tx.instant();
        s.tick = 1;
    });
    let tx = rt.transaction();
    let measured = rt.measure(&tx);
    assert_eq!(plain_slot_reuse_hits(), 1, "only plain-btn may reuse; modal nodes stay excluded");
    assert_eq!(rt.core().tree.storage_ptr(), ptr_before);
    assert!(!measured.delta.updated.contains(&plain_idx) && !measured.delta.inserted.contains(&plain_idx));
    for (label, idx) in [("modal-fresh", fresh_idx), ("modal-cloned", cloned_idx)] {
        assert!(
            measured.delta.updated.contains(&idx) || measured.delta.inserted.contains(&idx),
            "{label} must rebuild into CommitDelta instead of plain reuse"
        );
    }
    rt.core_mut().discard_measured(measured);

    rt.update(|s, tx| {
        tx.instant();
        s.tick = 2;
    });
    rt.frame(1.0 / 60.0);
    let mut fresh = Runtime::new(rt.state.clone(), view, (240.0, 200.0), env);
    fresh.frame(0.0);
    assert_plain_parity(&rt, &fresh, "modal-excluded");
}

#[test]
fn small_container_with_nested_and_memo_child_coalesces_and_rolls_back() {
    use super::super::{plain_slot_reuse_hits, reset_plain_slot_reuse_hits};
    use crate::{Color, TxHandler, el, memo};

    #[derive(Clone)]
    struct S {
        tick: u32,
        memo_ver: u32,
        nested_ver: u32,
        flip_color: bool,
        outer_clicks: u32,
        last_nested: u32,
        outer_press: TxHandler,
        nested_press_a: TxHandler,
        nested_press_b: TxHandler,
    }

    const BLUE: Color = Color { r: 0.18, g: 0.36, b: 0.72, a: 1.0 };
    const RED: Color = Color { r: 0.76, g: 0.22, b: 0.2, a: 1.0 };

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let nested_h = if s.nested_ver == 0 {
            s.nested_press_a.clone()
        } else {
            s.nested_press_b.clone()
        };
        let fill = if s.flip_color { RED } else { BLUE };
        let memo_ver = s.memo_ver;
        col()
            .key("root")
            .size(320.0, 200.0)
            .child(
                col()
                    .key("card")
                    .size(240.0, 120.0)
                    .on_press(s.outer_press.clone())
                    .child(row().key("mid").size(120.0, 32.0).child(
                        row().key("nested-wrap").size(120.0, 32.0).child(
                            el().key("nested-btn").size(80.0, 24.0).fill(fill).on_press(nested_h),
                        ),
                    ))
                    .child(memo("card-memo", memo_ver, move || {
                        row()
                            .key("memo-box")
                            .size(120.0, 24.0)
                            .child(text(format!("cached-{memo_ver}")).color(Color::WHITE))
                    })),
            )
            .child(
                row()
                    .key("memo-only-wrap")
                    .size(120.0, 24.0)
                    .child(memo("solo-memo", 0u32, || {
                        row().key("solo-box").size(80.0, 20.0).child(text("solo").color(Color::WHITE))
                    })),
            )
            .child(text(format!("t{}", s.tick)).key("tick"))
    }

    let init = S {
        tick: 0,
        memo_ver: 0,
        nested_ver: 0,
        flip_color: false,
        outer_clicks: 0,
        last_nested: 0,
        outer_press: TxHandler::new(|s: &mut S, _| s.outer_clicks += 1),
        nested_press_a: TxHandler::new(|s: &mut S, _| s.last_nested = 1),
        nested_press_b: TxHandler::new(|s: &mut S, _| s.last_nested = 2),
    };
    let env = Env::new(true, 1.0);
    let mut rt = Runtime::new(init, view, (320.0, 200.0), env);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    let builds0 = rt.core().commit.memo_builds();
    let card_idx = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("card")).unwrap();
    let wrap_idx = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("memo-only-wrap")).unwrap();
    let tick_idx = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("tick")).unwrap();
    let reused_slots: Vec<usize> = rt
        .core()
        .tree
        .walk_present_from(card_idx)
        .chain(rt.core().tree.walk_present_from(wrap_idx))
        .collect();
    let ptr_before = rt.core().tree.storage_ptr();

    // 1. Steady tick: `card` and `memo-only-wrap` subtrees reuse in place out of CommitDelta.
    reset_plain_slot_reuse_hits();
    rt.update(|s, tx| {
        tx.instant();
        s.tick = 1;
    });
    let tx = rt.transaction();
    let measured = rt.measure(&tx);
    assert_eq!(plain_slot_reuse_hits(), 4);
    assert_eq!(rt.core().tree.storage_ptr(), ptr_before);
    for &s in &reused_slots {
        assert!(
            !measured.delta.updated.contains(&s) && !measured.delta.inserted.contains(&s),
            "reused slot {s} must stay out of CommitDelta"
        );
    }
    assert!(measured.delta.updated.contains(&tick_idx) || measured.delta.inserted.contains(&tick_idx));
    rt.core_mut().discard_measured(measured);
    assert!(rt.core().tree.iter_nodes().all(|n| !n.is_moved_stub()));

    // 2. Commit steady rebuild and verify handlers + memo reuse count.
    reset_plain_slot_reuse_hits();
    rt.update(|s, tx| {
        tx.instant();
        s.tick = 2;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().commit.memo_builds(), builds0, "memos must stay cached");
    assert_eq!(rt.core().commit.memo_reuse.last_reused_nodes, 4, "only memo nodes count as memo-reused");
    assert_eq!(plain_slot_reuse_hits(), 4);

    let click_bare_card = |rt: &mut Runtime<S>| {
        let r = rt.core().node_target(card_idx);
        rt.pointer_move(r[2] - 12.0, r[3] - 12.0);
        rt.frame(1.0 / 60.0);
        rt.pointer_down(r[2] - 12.0, r[3] - 12.0);
        rt.pointer_up(r[2] - 12.0, r[3] - 12.0);
        rt.frame(1.0 / 60.0);
    };
    rt.click("nested-btn");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.last_nested, 1);
    let outer_before = rt.state.outer_clicks;
    click_bare_card(&mut rt);
    assert_eq!(rt.state.outer_clicks, outer_before + 1, "coalesced container on_press must fire");

    // 3. Swap nested handler only (same layout): container rolls back to non-reused root,
    //    preserving `card`'s own `on_press` handler while firing the updated nested handler.
    rt.update(|s, tx| {
        tx.instant();
        s.nested_ver = 1;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().commit.memo_builds(), builds0, "sibling memo must remain cached");
    rt.click("nested-btn");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.last_nested, 2, "updated nested handler must fire after rollback");
    let outer_before2 = rt.state.outer_clicks;
    click_bare_card(&mut rt);
    assert_eq!(
        rt.state.outer_clicks,
        outer_before2 + 1,
        "PlainContainerFrame rollback must preserve the container root's on_press handler"
    );

    let mut fresh = Runtime::new(rt.state.clone(), view, (320.0, 200.0), env);
    fresh.frame(0.0);
    assert_plain_parity(&rt, &fresh, "nested-handler-rollback");

    // 4. Mutate nested color and memo version: clean rebuild matches fresh parity.
    rt.update(|s, tx| {
        tx.instant();
        s.flip_color = true;
        s.memo_ver = 1;
    });
    rt.frame(1.0 / 60.0);
    let mut fresh2 = Runtime::new(rt.state.clone(), view, (320.0, 200.0), env);
    fresh2.frame(0.0);
    assert_plain_parity(&rt, &fresh2, "nested-color-and-memo-change");
}

#[cfg(not(target_arch = "wasm32"))]
fn find_node_by_key<'a, S: 'static>(
    rt: &'a Runtime<S>,
    key: &str,
) -> &'a crate::runtime::types::Node {
    rt.core()
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key}"))
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn deferred_offscreen_dirty_text_patches_in_place_and_matches_fresh_on_scroll() {
    use super::super::{
        plain_slot_defer_patch_hits, plain_slot_reuse_hits, reset_plain_slot_reuse_hits,
    };
    use crate::el::text_fmt;
    use crate::{Color, ScrollSpec, TextStyle};

    const ROWS: usize = 128;
    const ROW_H: f32 = 64.0;
    const FG: Color = Color { r: 0.9, g: 0.92, b: 0.96, a: 1.0 };

    #[derive(Clone)]
    struct S { tick: u32, wrap_long: bool, direct_scroll: bool }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.foreground(FG);
        let make_row = |i: usize| {
            let title = text(format!("row-{i:03}"))
                .key(format!("title-{i}"))
                .font(TextStyle::new(12.0, 500.0))
                .color(Color::WHITE)
                .w(90.0)
                .truncate();
            let meta = if i == 80 && s.wrap_long {
                text_fmt(format_args!(
                    "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda #{}",
                    s.tick
                ))
            } else {
                text_fmt(format_args!("slot-{} #{}", i % 31, s.tick))
            }
            .key(format!("meta-{i}"))
            .font(TextStyle::new(12.0, 400.0))
            .grow(1.0)
            .shrink()
            .wrap();
            row().key(format!("r{i}")).w_full().h(ROW_H).center_y().child(title).child(meta)
        };
        let vp_base = col().key("vp").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default());
        let vp = if s.direct_scroll {
            vp_base.children((0..ROWS).map(make_row))
        } else {
            vp_base.child(col().key("list").w_full().children((0..ROWS).map(make_row)))
        };
        col().key("root").w_full().h_full().child(vp)
    }

    let init = S { tick: 0, wrap_long: false, direct_scroll: false };
    let mut rt = Runtime::new(init.clone(), view, (600.0, 240.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    let mut reference = Runtime::new(init, view, (600.0, 240.0), Env::new(true, 1.0));
    reference.core_mut().commit.eager_scroll_cull.disable_for_test = true;
    rt.frame(0.0);
    reference.frame(0.0);
    assert!(find_node_by_key(&rt, "meta-80").deferred_offscreen());
    assert!(find_node_by_key(&rt, "meta-80").text_layout().is_none());

    // Commit 1: mutate every row while row 80 stays offscreen, growing meta-80 to multi-line text.
    reset_plain_slot_reuse_hits();
    for r in [&mut rt, &mut reference] {
        r.update(|s, tx| { s.tick = 1; s.wrap_long = true; tx.instant(); });
        r.frame(1.0 / 60.0);
    }
    assert!(
        plain_slot_defer_patch_hits() >= 80,
        "expected offscreen dirty rows to patch in place (got {} defer hits, {} reuse hits)",
        plain_slot_defer_patch_hits(),
        plain_slot_reuse_hits(),
    );
    let m80_1 = find_node_by_key(&rt, "meta-80");
    assert!(m80_1.deferred_offscreen() && m80_1.text_layout().is_none());
    let spec_1 = m80_1.text_spec().expect("meta-80 text spec");
    assert!(spec_1.shape().is_none(), "patched offscreen leaf must defer shape keying");
    assert!(spec_1.content_str().contains("alpha beta") && spec_1.content_str().ends_with("#1"));
    assert_eq!(
        [spec_1.color.r, spec_1.color.g, spec_1.color.b, spec_1.color.a].map(f32::to_bits),
        [FG.r, FG.g, FG.b, FG.a].map(f32::to_bits),
    );
    assert_instances_parity(&rt, &reference, "offscreen-patch-tick-1");

    // Commits 2 & 3: narrow viewport while offscreen and patch again.
    for r in [&mut rt, &mut reference] {
        r.set_viewport((300.0, 240.0), 1.0);
        r.frame(2.0 / 60.0);
    }
    reset_plain_slot_reuse_hits();
    for r in [&mut rt, &mut reference] {
        r.update(|s, tx| { s.tick = 2; tx.instant(); });
        r.frame(3.0 / 60.0);
    }
    assert!(
        plain_slot_defer_patch_hits() >= 80,
        "expected offscreen dirty rows to patch after resize (got {})",
        plain_slot_defer_patch_hits(),
    );
    assert_instances_parity(&rt, &reference, "offscreen-patch-after-resize");

    // Commit 4: scroll patched row 80 into view and verify exact layout & paint parity.
    let target_y = 78.0 * ROW_H;
    for r in [&mut rt, &mut reference] {
        r.update(|_, tx| tx.scroll_to_y("vp", target_y));
        r.frame(4.0 / 60.0);
    }
    let m80_vis = find_node_by_key(&rt, "meta-80");
    let r80_vis = find_node_by_key(&reference, "meta-80");
    let short_h = reference.geom().h(find_node_by_key(&reference, "meta-79"));
    let (m80_l, r80_l) = (rt.node_local_of(m80_vis), reference.node_local_of(r80_vis));
    assert!(!m80_vis.deferred_offscreen() && m80_vis.text_layout().is_some());
    assert!(m80_vis.text_spec().is_some_and(|t| t.content_str().ends_with("#2")));
    assert!(m80_l.h > short_h, "wrapped row 80 must grow taller than single-line sibling");
    assert_eq!(m80_l.x.to_bits(), r80_l.x.to_bits());
    assert_eq!(m80_l.y.to_bits(), r80_l.y.to_bits());
    assert_eq!(m80_l.w.to_bits(), r80_l.w.to_bits());
    assert_eq!(m80_l.h.to_bits(), r80_l.h.to_bits());
    assert_eq!(rt.node_target(rt.tree.find_slot(|n| std::ptr::eq(n, m80_vis)).unwrap()).map(f32::to_bits), reference.node_target(reference.tree.find_slot(|n| std::ptr::eq(n, r80_vis)).unwrap()).map(f32::to_bits));
    assert_instances_parity(&rt, &reference, "scrolled-to-row-80-vs-ref");

    // Compare settled output against a brand-new Runtime built directly at the final state.
    let mut fresh = Runtime::new(rt.state.clone(), view, (300.0, 240.0), Env::new(true, 1.0));
    fresh.frame(0.0);
    fresh.update(|_, tx| tx.scroll_to_y("vp", target_y));
    fresh.frame(1.0 / 60.0);
    rt.frame(10.0);
    fresh.frame(10.0);
    assert_instances_parity(&rt, &fresh, "scrolled-to-row-80-vs-fresh");

    // Direct-scroll children (no inner wrapper container) hit the owned patch path in iter.rs.
    let mut direct = Runtime::new(S { tick: 0, wrap_long: false, direct_scroll: true }, view, (600.0, 240.0), Env::new(true, 1.0));
    direct.set_paint_keep_strict(true);
    direct.frame(0.0);
    reset_plain_slot_reuse_hits();
    direct.update(|s, tx| { s.tick = 1; tx.instant(); });
    direct.frame(1.0 / 60.0);
    assert!(
        plain_slot_defer_patch_hits() >= 80,
        "direct-scroll offscreen rows must patch in place (got {})",
        plain_slot_defer_patch_hits(),
    );
    assert_eq!(direct.paint_keep_mismatches(), 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn deferred_offscreen_text_patch_gates_a11y_features_and_memo() {
    use super::super::{plain_slot_defer_patch_hits, reset_plain_slot_reuse_hits};
    use crate::{Color, ScrollSpec, TextStyle, memo};

    const ROWS: usize = 96;
    const TARGET: usize = 80;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode { Plain, Selectable, Truncate, ElideMiddle, OnLayout, WrappedMemo }
    #[derive(Clone)]
    struct S { tick: u32, mode: Mode }

    fn build_rows(tick: u32, mode: Mode) -> El {
        col().key("list").w_full().children((0..ROWS).map(|i| {
            let label = if i == TARGET { format!("target-value-{tick}") } else { format!("steady-{i:03}") };
            let mut leaf = text(label).key(format!("leaf-{i}")).font(TextStyle::new(12.0, 400.0)).color(Color::WHITE);
            if i == TARGET {
                leaf = match mode {
                    Mode::Plain | Mode::WrappedMemo => leaf,
                    Mode::Selectable => leaf.selectable(true),
                    Mode::Truncate => leaf.truncate(),
                    Mode::ElideMiddle => leaf.elide_middle(),
                    Mode::OnLayout => leaf.on_layout(|_: &mut S, _| {}),
                };
            }
            row().key(format!("r{i}")).w_full().h(32.0).child(leaf)
        }))
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let (tick, mode) = (s.tick, s.mode);
        let content = if mode == Mode::WrappedMemo {
            memo("memo-list", tick, move || build_rows(tick, mode))
        } else {
            build_rows(tick, mode)
        };
        col().key("root").w_full().h_full().child(
            col().key("vp").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(content),
        )
    }

    let mut t = 0.0;
    let init = S { tick: 0, mode: Mode::Plain };
    let mut rt = Runtime::new(init.clone(), view, (600.0, 240.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    let mut reference = Runtime::new(init, view, (600.0, 240.0), Env::new(true, 1.0));
    reference.core_mut().commit.eager_scroll_cull.disable_for_test = true;
    rt.frame(t);
    reference.frame(t);

    for (mode, expect_hits) in [
        (Mode::Plain, 1u64),
        (Mode::Selectable, 0),
        (Mode::Truncate, 0),
        (Mode::ElideMiddle, 0),
        (Mode::OnLayout, 0),
        (Mode::WrappedMemo, 0),
        (Mode::Plain, 1),
    ] {
        t += 1.0 / 60.0;
        for r in [&mut rt, &mut reference] { r.update(|s, tx| { s.mode = mode; tx.instant(); }); r.frame(t); }
        t += 1.0 / 60.0;
        reset_plain_slot_reuse_hits();
        for r in [&mut rt, &mut reference] { r.update(|s, tx| { s.tick += 1; tx.instant(); }); r.frame(t); }
        assert_eq!(plain_slot_defer_patch_hits(), expect_hits, "tick {}", rt.state.tick);
    }

    // Activating accessibility materializes the patched text and disables further deferred patches.
    for r in [&mut rt, &mut reference] {
        r.a11y_activate("test");
        let _ = r.a11y_update();
    }
    let expected = format!("target-value-{}", rt.state.tick);
    let leaf = find_node_by_key(&rt, "leaf-80");
    assert!(!leaf.deferred_offscreen() && leaf.text_layout().is_some());
    assert_eq!(leaf.text_spec().unwrap().content_str(), expected);
    t += 1.0 / 60.0;
    for r in [&mut rt, &mut reference] {
        r.frame(t);
    }
    assert_eq!(rt.a11y_json(), reference.a11y_json());

    t += 1.0 / 60.0;
    reset_plain_slot_reuse_hits();
    for r in [&mut rt, &mut reference] { r.update(|s, tx| { s.tick += 1; tx.instant(); }); r.frame(t); }
    assert_eq!(plain_slot_defer_patch_hits(), 0, "a11y_active must gate off deferred patching");
    assert_eq!(rt.a11y_json(), reference.a11y_json());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn deferred_offscreen_text_patch_aba_clears_leaf_hash() {
    use super::super::{plain_slot_defer_patch_hits, reset_plain_slot_reuse_hits};
    use crate::{Color, ScrollSpec, TextStyle};

    const ROWS: usize = 128;
    const ROW_H: f32 = 32.0;
    const A: &str = "short";
    const B: &str = "much-wider-offscreen-label-0123456789";
    #[derive(Clone)]
    struct S { label: &'static str }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let rows = (0..ROWS).map(|i| {
            let lbl = if i == 2 {
                text(s.label).key("meta-2")
            } else {
                text(format!("row-{i:03}"))
            };
            row().key(format!("r{i}")).w_full().h(ROW_H).child(lbl.font(TextStyle::new(12.0, 400.0)).color(Color::WHITE))
        });
        col().key("root").w_full().h_full().child(
            col().key("vp").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default())
                .child(col().key("list").w_full().children(rows)),
        )
    }

    let mut rt = Runtime::new(S { label: A }, view, (600.0, 240.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    let mut reference = Runtime::new(S { label: A }, view, (600.0, 240.0), Env::new(true, 1.0));
    reference.core_mut().commit.eager_scroll_cull.disable_for_test = true;
    for r in [&mut rt, &mut reference] { r.frame(0.0); }
    let id = find_node_by_key(&rt, "meta-2").id;
    let a_hash = rt.core().commit.layout.measure_hash(id.0);
    let a_w = reference.geom().w(find_node_by_key(&reference, "meta-2"));
    assert!(a_hash.flatten().is_some_and(|h| h != 0));

    // Scroll row 2 offscreen, then patch A -> B while deferred.
    for r in [&mut rt, &mut reference] { r.update(|_, tx| tx.scroll_to_y("vp", 100.0 * ROW_H)); r.frame(1.0 / 60.0); r.frame(2.0 / 60.0); }
    assert!(find_node_by_key(&rt, "meta-2").deferred_offscreen());
    reset_plain_slot_reuse_hits();
    for r in [&mut rt, &mut reference] { r.update(|s, tx| { s.label = B; tx.instant(); }); r.frame(3.0 / 60.0); }
    assert_eq!(plain_slot_defer_patch_hits(), 1);
    assert!(find_node_by_key(&rt, "meta-2").deferred_offscreen());
    assert_eq!(rt.core().commit.layout.measure_hash(id.0), Some(Some(0)));

    // Scroll back in with B, then mutate visible B -> A: cleared leaf hash forces re-measure.
    for r in [&mut rt, &mut reference] { r.update(|_, tx| tx.scroll_to_y("vp", 0.0)); r.frame(4.0 / 60.0); }
    let (m_b, r_b) = (find_node_by_key(&rt, "meta-2"), find_node_by_key(&reference, "meta-2"));
    assert!(!m_b.deferred_offscreen() && rt.geom().w(m_b) > a_w);
    assert_eq!(rt.geom().w(m_b).to_bits(), reference.geom().w(r_b).to_bits());
    assert_instances_parity(&rt, &reference, "aba-visible-B");

    for r in [&mut rt, &mut reference] { r.update(|s, tx| { s.label = A; tx.instant(); }); r.frame(5.0 / 60.0); }
    let (m_a, r_a) = (find_node_by_key(&rt, "meta-2"), find_node_by_key(&reference, "meta-2"));
    assert_eq!(rt.geom().w(m_a).to_bits(), a_w.to_bits());
    assert_eq!(rt.geom().w(m_a).to_bits(), reference.geom().w(r_a).to_bits());
    assert_eq!(rt.node_target(rt.tree.find_slot(|n| std::ptr::eq(n, m_a)).unwrap()).map(f32::to_bits), reference.node_target(reference.tree.find_slot(|n| std::ptr::eq(n, r_a)).unwrap()).map(f32::to_bits));
    assert_eq!(rt.core().commit.layout.measure_hash(id.0), a_hash);
    assert_instances_parity(&rt, &reference, "aba-visible-A");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn deferred_offscreen_text_patch_child_memo_gate_and_discard_rollback() {
    use super::super::{plain_slot_defer_patch_hits, reset_plain_slot_reuse_hits};
    use crate::{Color, ScrollSpec, TextStyle, memo};

    #[derive(Clone)]
    struct S { label: &'static str, child_memo: bool, unscroll: bool }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let rows = (0..96usize).map(|i| {
            let r = row().key(format!("r{i}")).w_full().h(32.0);
            if i == 50 && s.child_memo {
                r.child(memo("inner-memo", 0u32, || row().key("memo-box").h(20.0).child(text("m").color(Color::WHITE))))
            } else if i == 80 {
                r.child(text(s.label).key("leaf-80").font(TextStyle::new(12.0, 400.0)).color(Color::WHITE))
                    .child(text("sib").key("sib-80").font(TextStyle::new(12.0, 400.0)).color(Color::WHITE))
            } else {
                r.child(text(format!("s-{i}")).font(TextStyle::new(12.0, 400.0)).color(Color::WHITE))
            }
        });
        let vp = col().key("vp").w_full().grow(1.0).min_h(0.0);
        let vp = if s.unscroll { vp } else { vp.scroll(ScrollSpec::default()) };
        col().key("root").w_full().h_full().child(vp.child(col().key("list").w_full().children(rows)))
    }

    let mut rt = Runtime::new(S { label: "old", child_memo: false, unscroll: false }, view, (600.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let leaf0 = find_node_by_key(&rt, "leaf-80");
    let (id, old_te, old_ne) = (leaf0.id, leaf0.text_epoch(), leaf0.epoch());
    let (r80_slot, sib_slot) = (find_node_by_key(&rt, "r80").taffy, find_node_by_key(&rt, "sib-80").taffy);
    let old_hash = rt.core().commit.layout.measure_hash(id.0);
    assert!(leaf0.deferred_offscreen() && old_hash.flatten().is_some_and(|h| h != 0));

    // Discarded measure (both still-offscreen and woken multi-child row) restores full row state.
    for unscroll in [false, true] {
        reset_plain_slot_reuse_hits();
        rt.update(|s, tx| { s.label = "new"; s.unscroll = unscroll; tx.instant(); });
        let tx = rt.transaction();
        let measured = rt.measure(&tx);
        assert_eq!(plain_slot_defer_patch_hits(), 1);
        assert_eq!(measured.layout.measure_hash(id.0), Some(Some(0)));
        assert_eq!(rt.core().tree.iter_nodes().find(|n| n.id == id).unwrap().text_spec().unwrap().content_str(), "new");
        if unscroll {
            let ms = rt.core().tree.iter_nodes().find(|n| n.key.as_deref() == Some("sib-80")).unwrap();
            assert!(!ms.deferred_offscreen() && ms.text_layout().is_some());
        }
        rt.core_mut().discard_measured(measured);
        assert!(rt.core().tree.iter_nodes().all(|n| !n.is_moved_stub()));
        let (rl, rs) = (find_node_by_key(&rt, "leaf-80"), find_node_by_key(&rt, "sib-80"));
        assert_eq!((rl.text_spec().unwrap().content_str(), rl.text_epoch(), rl.epoch()), ("old", old_te, old_ne));
        assert!(rl.deferred_offscreen() && rl.text_layout().is_none() && rs.deferred_offscreen() && rs.text_layout().is_none());
        assert_eq!(rt.core().commit.layout.measure_hash(id.0), old_hash);
        assert!(!rt.core().commit.layout.has_cached_layout(r80_slot) && !rt.core().commit.layout.has_cached_layout(sib_slot));
    }

    // Child-level memo rooted strictly inside a row disables deferred patching via interval overlap.
    rt.update(|s, tx| { s.label = "old"; s.unscroll = false; s.child_memo = true; tx.instant(); });
    rt.frame(1.0 / 60.0);
    let r50_idx = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("r50")).unwrap();
    assert!(rt.core().commit.memo_reuse.flattened.values().any(|f| rt.core().tree.node(f.root_slot).parent() == Some(r50_idx)));
    reset_plain_slot_reuse_hits();
    rt.update(|s, tx| { s.label = "new"; tx.instant(); });
    rt.frame(2.0 / 60.0);
    assert_eq!(plain_slot_defer_patch_hits(), 0);
    assert_eq!(find_node_by_key(&rt, "leaf-80").text_spec().unwrap().content_str(), "new");
}
