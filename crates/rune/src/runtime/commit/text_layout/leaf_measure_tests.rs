use crate::{Cx, El, Env, GridTrack, Runtime, TextStyle, el, text};

#[test]
fn min_content_probe_rebreaks_in_place_without_leaking_fit_slack_cache_entry() {
    const SAMPLE: &str =
        "Wrapping grid cell text probed at MinContent and laid out at a definite track width.";

    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().w(240.0)
            .grid_columns(&[
                GridTrack::minmax(GridTrack::min_content(), GridTrack::fr(1.0)),
                GridTrack::fixed(40.0),
            ])
            .child(
                text(SAMPLE)
                    .key("cell")
                    .font(TextStyle::new(14.0, 400.0))
                    .wrap(),
            )
            .child(el().h(20.0))
    }

    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let cell = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("cell"))
        .expect("cell node");
    let layout = cell
        .text_layout()
        .and_then(crate::text::TextLayout::single)
        .expect("single text layout");
    assert!(layout.len() > 1, "cell text must wrap inside the 200 pt track");
    assert_eq!(
        rt.core().text.shaped,
        1,
        "MinContent -> Definite must shape once",
    );
    assert_eq!(
        rt.core().text.cached_layout_count(),
        1,
        "MinContent probe must rebreak in place without leaking a FIT_SLACK cache entry",
    );
}

#[test]
fn single_line_leaf_measure_reuses_kept_layout_and_stores_fresh_start_layout() {
    #[derive(Clone)]
    struct State {
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        crate::col()
            .w_full()
            .gap(4.0)
            .child(
                text("Static single-line status label")
                    .key("static_lbl")
                    .font(TextStyle::new(14.0, 400.0))
                    .w_full()
                    .truncate(),
            )
            .child(
                text(format!("Dynamic tick {}", s.tick))
                    .key("dyn_lbl")
                    .font(TextStyle::new(14.0, 400.0)),
            )
    }

    let _ = crate::runtime::commit::relayout::take_lay_out_text_calls();
    let mut rt = Runtime::new(State { tick: 0 }, view, (960.0, 200.0), Env::new(true, 2.0));
    rt.frame(0.0);
    // Both single-line Alignment::Start leaves were measured in Taffy and stored on their nodes,
    // so solve_inner needs zero redundant lay_out_text calls.
    assert_eq!(
        crate::runtime::commit::relayout::take_lay_out_text_calls(),
        0,
        "fresh single-line Start leaves measured by Taffy should not re-query lay_out_text"
    );

    let static_ptr = std::rc::Rc::as_ptr(
        rt.core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some("static_lbl"))
            .unwrap()
            .text_layout()
            .unwrap()
            .single()
            .unwrap(),
    );

    // Resize 960 -> 1280: kept single-line layout stays on the node across Taffy measurement.
    let shaped_before = rt.core().text.shaped;
    let _ = crate::runtime::commit::relayout::take_lay_out_text_calls();
    rt.set_viewport((1280.0, 200.0), 2.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(crate::runtime::commit::relayout::take_lay_out_text_calls(), 0);
    assert_eq!(rt.core().text.shaped, shaped_before);
    let static_ptr_after = std::rc::Rc::as_ptr(
        rt.core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some("static_lbl"))
            .unwrap()
            .text_layout()
            .unwrap()
            .single()
            .unwrap(),
    );
    assert_eq!(static_ptr_after, static_ptr, "single-line layout must survive leaf_measure intact");
}

#[test]
fn remeasured_narrow_memo_truncate_keeps_ellipsis_at_same_width() {
    #[derive(Clone)]
    struct State {
        pad_top: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let card = crate::memo("narrow_trunc", 1u32, || {
            text("A long single-line label that must stay truncated with an ellipsis when remeasured")
                .font(TextStyle::new(14.0, 400.0))
                .w(96.0)
                .truncate()
        });
        crate::col()
            .key("root")
            .w_full()
            .pt(s.pad_top)
            .child(card)
    }

    let env = Env::new(true, 2.0);
    let mut rt = Runtime::new(State { pad_top: 4.0 }, view, (320.0, 200.0), env);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    let elided0 = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("narrow_trunc"))
        .unwrap()
        .elided;
    assert!(elided0.is_some(), "narrow truncated label must start elided");

    // Force Taffy to re-measure the memoized narrow leaf at the exact same width via a parent
    // padding change and again via a height-only Relayout.
    rt.update(|s, _| s.pad_top = 12.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert_eq!(
        rt.core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some("narrow_trunc"))
            .unwrap()
            .elided,
        elided0,
        "remeasured narrow memo label must keep its ellipsis"
    );

    rt.core_mut().commit.layout.mark_all_dirty();
    rt.set_viewport((320.0, 260.0), 2.0);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    let after = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("narrow_trunc"))
        .unwrap();
    assert_eq!(after.elided, elided0, "height-only Relayout must keep ellipsis");

    let mut fresh = Runtime::new(State { pad_top: 12.0 }, view, (320.0, 260.0), env);
    fresh.frame(0.0);
    let fresh_node = fresh
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("narrow_trunc"))
        .unwrap();
    assert_eq!(after.elided, fresh_node.elided);
    assert_eq!(
        after.text_layout().unwrap().view().full_width().to_bits(),
        fresh_node.text_layout().unwrap().view().full_width().to_bits()
    );
}

#[test]
fn font_epoch_bump_on_remeasured_memo_single_line_bumps_paint_epoch() {
    #[derive(Clone)]
    struct State {
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let heading = crate::memo("memo_head", 1u32, || {
            text("Memoized single-line heading")
                .key("memo_head")
                .font(TextStyle::new(14.0, 400.0))
        });
        crate::col()
            .key("root")
            .w_full()
            .gap(4.0)
            .child(heading)
            .child(text(format!("tick {}", s.tick)).key("tick"))
    }

    let env = Env::new(true, 1.0);
    let mut rt = Runtime::new(State { tick: 0 }, view, (360.0, 200.0), env);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    let epoch0 = rt.core().text.text_epoch();
    let head0 = {
        let n = rt
            .core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some("memo_head"))
            .unwrap();
        (n.text_layout().unwrap().clone(), n.epoch, n.text_epoch())
    };
    assert_eq!(head0.2, epoch0);

    let (orig_sans, orig_mono) = {
        let (s, m) = rt.core().text.families();
        (s.to_owned(), m.to_owned())
    };
    let next_sans = if orig_sans == "monospace" { "sans-serif" } else { "monospace" };
    assert!(rt.core_mut().text.set_families(next_sans, &orig_mono));
    let epoch1 = rt.core().text.text_epoch();
    assert_ne!(epoch1, epoch0);

    // Sibling tick triggers a memo-reused Rebuild where Taffy re-measures `memo_head` in the new
    // font epoch; leaf_measure must not clobber `text_epoch` before solve_inner bumps `epoch`.
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);

    let head1 = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("memo_head"))
        .unwrap();
    assert_eq!(head1.text_epoch(), epoch1);
    assert_ne!(head1.text_layout().unwrap().address(), head0.0.address());
    assert_ne!(head1.epoch, head0.1, "font-epoch reshape must bump PaintKeep epoch");

    let _ = rt.core_mut().text.set_families(&orig_sans, &orig_mono);
}

#[test]
fn unmounting_single_line_text_layouts_reclaim_when_sibling_carries_layout() {
    struct State {
        show_many: bool,
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = crate::col()
            .key("root")
            .w_full()
            .child(
                text("Persistent single-line label")
                    .key("keep")
                    .font(TextStyle::new(14.0, 400.0)),
            )
            .child(
                text(format!("tick {}", s.tick))
                    .key("tick")
                    .font(TextStyle::new(14.0, 400.0)),
            );
        if s.show_many {
            for i in 0..64 {
                root = root.child(
                    text(format!("transient row {i}"))
                        .key(format!("row-{i}"))
                        .font(TextStyle::new(14.0, 400.0)),
                );
            }
        }
        root
    }

    let mut rt = Runtime::new(
        State { show_many: true, tick: 0 },
        view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        rt.core().text.cached_layout_count() >= 66,
        "initial commit must cache all 66 single-line layouts",
    );

    // Non-memoized rebuild: `keep` carries its single-line layout (`carried_non_reused == true`,
    // `reused.is_empty()`) while all 64 transient rows unmount. `touch_kept_layouts` must run
    // only after `old_nodes` drops so dead layouts are not stamped alive across `rest()`.
    rt.update(|s, tx| {
        tx.instant();
        s.show_many = false;
        s.tick = 1;
    });
    rt.frame(1.0 / 60.0);
    rt.rest();
    assert_eq!(
        rt.core().text.cached_layout_count(),
        2,
        "rest() must evict all unmounted layouts while retaining only live carried + fresh layouts",
    );
}

#[test]
fn editor_width_sweep_reversal_and_insert_transfer_owned_paragraphs_in_place() {
    struct App {
        edit: crate::TextEdit,
    }

    let mut lines: Vec<String> = (0..2000).map(|i| format!("row {i:04} plain")).collect();
    lines[0] = "Primary header line: amber lantern orchard quiet harbor copper meadow signal.".to_owned();
    lines[1] = "Secondary header line: ember tide under a juniper kestrel nimbus opal prism steady.".to_owned();
    let edit = crate::TextEdit::new(lines.join("\n"));

    fn view(s: &App, _: &mut Cx<App>) -> El {
        crate::col().w_full().child(
            crate::text_input(&s.edit, TextStyle::new(14.0, 400.0).lh(20.0))
                .key("editor")
                .w_full()
                .on_edit(|s: &mut App| &mut s.edit),
        )
    }

    let mut rt = Runtime::new(App { edit }, view, (760.0, 300.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    let (row0_ptr, row1_ptr, lines_760) = {
        let n = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("editor")).unwrap();
        let crate::text::TextLayout::Paragraphs(pl) = n.text_layout().expect("editor layout") else {
            panic!("expected ParagraphLayout");
        };
        assert!(pl.waiting(), "2000-line editor must start waiting");
        (
            std::rc::Rc::as_ptr(&pl.paragraphs[0].layout),
            std::rc::Rc::as_ptr(&pl.paragraphs[1].layout),
            pl.paragraphs[0].layout.len(),
        )
    };

    for (step, w) in [728.0f32, 640.0, 320.0, 760.0].into_iter().enumerate() {
        rt.set_viewport((w, 300.0), 1.0);
        rt.frame((step + 1) as f64 / 60.0);
        assert_eq!(rt.paint_keep_mismatches(), 0);
        let n = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("editor")).unwrap();
        let crate::text::TextLayout::Paragraphs(pl) = n.text_layout().expect("editor layout") else {
            panic!("expected ParagraphLayout");
        };
        assert_eq!(
            std::rc::Rc::as_ptr(&pl.paragraphs[0].layout),
            row0_ptr,
            "width {w} must transfer row 0 Rc<BrokenParagraph> in place"
        );
        if w == 320.0 {
            assert!(pl.paragraphs[0].layout.len() > lines_760, "row 0 must wrap at 320pt");
        } else if w == 760.0 {
            assert_eq!(pl.paragraphs[0].layout.len(), lines_760, "reversal to 760pt restores wrap");
        }
    }

    rt.update(|s, _| {
        s.edit.set_caret(0);
        s.edit.insert("q");
    });
    rt.frame(5.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    let n = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("editor")).unwrap();
    let crate::text::TextLayout::Paragraphs(pl) = n.text_layout().expect("editor layout") else {
        panic!("expected ParagraphLayout");
    };
    assert_eq!(pl.paragraph(0).unwrap().end as usize, lines[0].len() + 1, "insert(\"q\") must extend row 0");
    assert_eq!(
        std::rc::Rc::as_ptr(&pl.paragraphs[1].layout),
        row1_ptr,
        "post-reversal edit must preserve untouched row 1 layout"
    );
}

#[test]
fn editor_inside_grid_and_flex_preserves_intrinsic_probes_and_align_center_upgrades_in_place() {
    struct App {
        grid_edit: crate::TextEdit,
        flex_edit: crate::TextEdit,
        center_edit: crate::TextEdit,
        small_center: crate::TextEdit,
    }

    let make_doc = |tag: &str, count: usize| {
        let mut lines: Vec<String> = (0..count).map(|i| format!("{tag} line {i:04} plain")).collect();
        lines[0] = format!(
            "{tag} wrapping editor paragraph: amber lantern orchard quiet harbor copper meadow signal."
        );
        crate::TextEdit::new(lines.join("\n"))
    };

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let st = TextStyle::new(14.0, 400.0).lh(20.0);
        crate::col()
            .w_full()
            .gap(8.0)
            .child(
                el().w_full()
                    .grid_columns(&[
                        GridTrack::minmax(GridTrack::min_content(), GridTrack::fr(1.0)),
                        GridTrack::fixed(40.0),
                    ])
                    .child(crate::text_input(&s.grid_edit, st).key("grid_ed").on_edit(|s: &mut App| &mut s.grid_edit))
                    .child(el().h(20.0)),
            )
            .child(
                crate::row()
                    .w_full()
                    .child(
                        crate::text_input(&s.flex_edit, st)
                            .key("flex_ed")
                            .grow(1.0)
                            .shrink()
                            .on_edit(|s: &mut App| &mut s.flex_edit),
                    )
                    .child(el().w(40.0).h(20.0)),
            )
            .child(
                crate::text_input(&s.center_edit, st)
                    .key("center_ed")
                    .w_full()
                    .align(crate::Align::Center)
                    .on_edit(|s: &mut App| &mut s.center_edit),
            )
            .child(
                crate::text_input(&s.small_center, st)
                    .key("small_center")
                    .w_full()
                    .align(crate::Align::Center)
                    .on_edit(|s: &mut App| &mut s.small_center),
            )
    }

    let mut rt = Runtime::new(
        App {
            grid_edit: make_doc("grid", 120),
            flex_edit: make_doc("flex", 120),
            center_edit: make_doc("center", 2000),
            small_center: make_doc("small", 6),
        },
        view,
        (640.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    let (center_ptr0, small_id0) = {
        let cn = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("center_ed")).unwrap();
        let crate::text::TextLayout::Paragraphs(cpl) = cn.text_layout().expect("center layout") else {
            panic!("expected ParagraphLayout");
        };
        assert!(cpl.waiting());
        assert!(
            cpl.paragraphs[1].layout.get(0).unwrap().metrics().offset > 10.0,
            "Align::Center line must be horizontally centered"
        );
        let sn = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("small_center")).unwrap();
        let crate::text::TextLayout::Paragraphs(spl) = sn.text_layout().expect("small center layout") else {
            panic!("expected ParagraphLayout");
        };
        assert!(!spl.waiting());
        (std::rc::Rc::as_ptr(&cpl.paragraphs[0].layout), spl.id())
    };

    rt.set_viewport((440.0, 300.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);

    for key in ["grid_ed", "flex_ed", "center_ed", "small_center"] {
        let n = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).unwrap();
        let crate::text::TextLayout::Paragraphs(pl) = n.text_layout().expect("editor layout") else {
            panic!("{key}: expected ParagraphLayout");
        };
        assert!(pl.paragraphs[0].layout.len() > 1, "{key} must wrap after narrowing to 440pt");
    }
    let center_node = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("center_ed")).unwrap();
    let crate::text::TextLayout::Paragraphs(center_pl) = center_node.text_layout().unwrap() else {
        panic!("expected ParagraphLayout");
    };
    assert_eq!(
        std::rc::Rc::as_ptr(&center_pl.paragraphs[0].layout),
        center_ptr0,
        "Align::Center same-commit Start -> Center upgrade must transfer row 0 in place"
    );
    assert!(
        center_pl.paragraphs[1].layout.get(0).unwrap().metrics().offset > 10.0,
        "Align::Center must remain centered after resize"
    );

    // Small settled Align::Center reversal 640 -> 440 -> 640 hits warm cache entry.
    rt.set_viewport((640.0, 300.0), 1.0);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    let sn = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("small_center")).unwrap();
    let crate::text::TextLayout::Paragraphs(spl) = sn.text_layout().unwrap() else {
        panic!("expected ParagraphLayout");
    };
    assert_eq!(spl.id(), small_id0, "small settled Align::Center reversal must hit cache");
}

#[test]
fn content_height_and_frame_snapshot_leave_editor_paragraph_layout_immutable() {
    struct App {
        settled: crate::TextEdit,
        waiting: crate::TextEdit,
    }

    let mut settled_lines: Vec<String> = (0..6).map(|i| format!("settled {i} plain")).collect();
    settled_lines[0] = "Settled guard line: amber lantern orchard quiet harbor copper meadow signal.".to_owned();
    let mut waiting_lines: Vec<String> = (0..2000).map(|i| format!("waiting {i:04} plain")).collect();
    waiting_lines[0] = "Waiting guard line: amber lantern orchard quiet harbor copper meadow signal.".to_owned();

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let st = TextStyle::new(14.0, 400.0).lh(20.0);
        crate::col()
            .w_full()
            .child(crate::text_input(&s.settled, st).key("settled_ed").w_full().on_edit(|s: &mut App| &mut s.settled))
            .child(crate::text_input(&s.waiting, st).key("waiting_ed").w_full().on_edit(|s: &mut App| &mut s.waiting))
            .child(text("sensitive token").key("sec").font(st).secure())
    }

    let mut rt = Runtime::new(
        App {
            settled: crate::TextEdit::new(settled_lines.join("\n")),
            waiting: crate::TextEdit::new(waiting_lines.join("\n")),
        },
        view,
        (640.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let capture = |rt: &Runtime<App>, key: &str| {
        let n = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).unwrap();
        let crate::text::TextLayout::Paragraphs(pl) = n.text_layout().expect("editor layout") else {
            panic!("{key}: expected ParagraphLayout");
        };
        (pl.id(), std::rc::Rc::as_ptr(pl), std::rc::Rc::as_ptr(&pl.paragraphs[0].layout), pl.paragraphs[0].layout.len())
    };
    let settled_before = capture(&rt, "settled_ed");
    let waiting_before = capture(&rt, "waiting_ed");

    assert!(rt.content_height() > 0.0, "content_height probe must measure editors");
    assert_eq!(capture(&rt, "settled_ed"), settled_before, "content_height() must leave settled editor untouched");
    assert_eq!(capture(&rt, "waiting_ed"), waiting_before, "content_height() must leave waiting editor untouched");

    // frame_snapshot() with an unmasked `.secure()` sibling runs masked layout (`mask_unmasked_secure = true`).
    let _snap = rt.frame_snapshot(1.0 / 60.0);
    assert_eq!(
        capture(&rt, "settled_ed"),
        settled_before,
        "frame_snapshot() must leave settled editor layout untouched"
    );

    rt.set_viewport((320.0, 240.0), 1.0);
    rt.frame(2.0 / 60.0);
    let waiting_after = capture(&rt, "waiting_ed");
    assert_eq!(waiting_after.2, waiting_before.2, "subsequent committing resize still transfers waiting row 0 in place");
    assert!(waiting_after.3 > waiting_before.3, "narrowing to 320pt must wrap row 0");
}

#[test]
fn live_size_probe_at_unchanged_final_width_restores_exact_width_and_alignment() {
    struct App {
        side_w: crate::Live<f32>,
        center_edit: crate::TextEdit,
        end_edit: crate::TextEdit,
        grid_edit: crate::TextEdit,
    }

    let make_doc = |tag: &str| {
        let mut lines: Vec<String> = (0..120).map(|i| format!("{tag} row {i:03} plain")).collect();
        lines[0] = format!("{tag} probe line: amber lantern orchard quiet harbor copper meadow signal.");
        crate::TextEdit::new(lines.join("\n"))
    };

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let st = TextStyle::new(14.0, 400.0).lh(20.0);
        crate::col()
            .w(640.0)
            .h_full()
            .gap(8.0)
            .child(
                crate::row()
                    .w_full()
                    .child(el().key("live_side").w(100.0).live_width(&s.side_w).h(20.0))
                    .child(
                        crate::col()
                            .grow(1.0)
                            .max_w(320.0)
                            .gap(4.0)
                            .child(
                                crate::text_input(&s.center_edit, st)
                                    .key("live_center")
                                    .w_full()
                                    .align(crate::Align::Center)
                                    .on_edit(|s: &mut App| &mut s.center_edit),
                            )
                            .child(
                                crate::text_input(&s.end_edit, st)
                                    .key("live_end")
                                    .w_full()
                                    .align(crate::Align::End)
                                    .on_edit(|s: &mut App| &mut s.end_edit),
                            ),
                    ),
            )
            .child(
                el().w_full()
                    .grid_columns(&[
                        GridTrack::auto(),
                        GridTrack::minmax(GridTrack::min_content(), GridTrack::fixed(320.0)),
                    ])
                    .child(el().key("grid_side").w(100.0).live_width(&s.side_w).h(20.0))
                    .child(
                        crate::text_input(&s.grid_edit, st)
                            .key("live_grid_center")
                            .w_full()
                            .align(crate::Align::Center)
                            .on_edit(|s: &mut App| &mut s.grid_edit),
                    ),
            )
    }

    let mut rt = Runtime::new(
        App {
            side_w: crate::Live::new(100.0),
            center_edit: make_doc("center"),
            end_edit: make_doc("end"),
            grid_edit: make_doc("grid"),
        },
        view,
        (640.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    let commits0 = rt.stats.commits;
    let width_of = |rt: &Runtime<App>, key: &str| {
        rt.core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some(key))
            .unwrap()
            .local
            .w
    };
    assert_eq!(width_of(&rt, "live_center"), 320.0);
    assert_eq!(width_of(&rt, "live_end"), 320.0);
    assert_eq!(width_of(&rt, "live_grid_center"), 320.0);

    // Live-width change dirties both the Flex row and the Grid container while every editor's
    // final resolved width stays fixed at 320pt. Taffy re-measures the editors at Alignment::Start
    // (and/or hypothetical flex/grid probe widths); relayout_text_node must still restore exact
    // final width and alignment.
    for (step, sw) in [140.0f32, 180.0, 120.0].into_iter().enumerate() {
        rt.state.side_w.set(sw);
        rt.frame((step + 1) as f64 / 60.0);
        assert_eq!(rt.stats.commits, commits0, "live_width sweep must stay on live_size fast path");
        assert_eq!(rt.paint_keep_mismatches(), 0);
        let expected_w = Some(320.0 + crate::runtime::commit::text_layout::FIT_SLACK);
        for (key, expected_align) in [
            ("live_center", crate::text::Alignment::Center),
            ("live_end", crate::text::Alignment::End),
            ("live_grid_center", crate::text::Alignment::Center),
        ] {
            let n = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).unwrap();
            assert_eq!(n.local.w, 320.0, "{key}: final width must stay 320pt at side_w={sw}");
            let crate::text::TextLayout::Paragraphs(pl) = n.text_layout().expect("editor layout") else {
                panic!("{key}: expected ParagraphLayout");
            };
            assert_eq!(pl.max_width(), expected_w, "{key}: committed max_width must match 320pt");
            assert_eq!(pl.align(), expected_align, "{key}: committed align must survive live_size probe");
            assert!(
                pl.paragraphs[1].layout.get(0).unwrap().metrics().offset > 10.0,
                "{key}: aligned line must keep non-zero horizontal offset"
            );
        }
        let c_off = rt
            .core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some("live_center"))
            .unwrap()
            .text_layout()
            .and_then(|l| match l {
                crate::text::TextLayout::Paragraphs(p) => Some(p.paragraphs[1].layout.get(0).unwrap().metrics().offset),
                _ => None,
            })
            .unwrap();
        let e_off = rt
            .core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some("live_end"))
            .unwrap()
            .text_layout()
            .and_then(|l| match l {
                crate::text::TextLayout::Paragraphs(p) => Some(p.paragraphs[1].layout.get(0).unwrap().metrics().offset),
                _ => None,
            })
            .unwrap();
        assert!(e_off > c_off, "Align::End offset ({e_off}) must exceed Align::Center offset ({c_off})");
    }
}

#[test]
fn flex_row_min_content_probe_typing_skips_rebreak_and_preserves_auto_min_size() {
    const INTER: &[u8] = include_bytes!("../../../../assets/Inter-Regular.ttf");
    struct App {
        edit: crate::TextEdit,
        narrow: crate::TextEdit,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let st = TextStyle::new(14.0, 400.0).lh(20.0);
        crate::col()
            .w_full()
            .child(
                crate::row().w_full().child(
                    crate::text_input(&s.edit, st)
                        .key("editor")
                        .grow(1.0)
                        .on_edit(|s: &mut App| &mut s.edit),
                ),
            )
            .child(
                crate::row().w(120.0).child(
                    crate::text_input(&s.narrow, st)
                        .key("narrow")
                        .grow(1.0)
                        .on_edit(|s: &mut App| &mut s.narrow),
                ),
            )
    }
    let seed =
        "In the morning everyone went to the park to watch a game and have some tea. ".repeat(360);
    let mut edit = crate::TextEdit::new(seed.clone());
    edit.focused = true;
    edit.set_caret(seed.len());
    let long_word = format!("{} tail", "W".repeat(320));
    let narrow = crate::TextEdit::new(long_word.clone());
    let mut rt = Runtime::with_text(
        App { edit, narrow },
        view,
        (440.0, 956.0),
        Env::new(true, 1.0),
        crate::text::TextSystem::new(&[INTER], ("Inter", "Inter")),
    );
    rt.frame(0.0);
    rt.update(|s, _| s.edit.insert("a"));
    rt.frame(1.0 / 60.0);
    let rebroken0 = rt.core().text.rebroken;
    for (step, ch) in ["b", "c", "d", "e", " ", "f", "g", "h"]
        .into_iter()
        .enumerate()
    {
        rt.update(|s, _| s.edit.insert(ch));
        rt.frame((step + 2) as f64 / 60.0);
    }
    assert_eq!(
        rt.core().text.rebroken,
        rebroken0,
        "warm flex-row edits must reuse the predicted definite layout with 0 width-0 rebreaks",
    );
    let final_text = format!("{seed}abcde fgh");
    let mut cold = Runtime::with_text(
        App {
            edit: crate::TextEdit::new(final_text),
            narrow: crate::TextEdit::new(long_word),
        },
        view,
        (440.0, 956.0),
        Env::new(true, 1.0),
        crate::text::TextSystem::new(&[INTER], ("Inter", "Inter")),
    );
    cold.frame(0.0);
    let find_rect = |r: &Runtime<App>, k: &str| {
        let n = r
            .core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some(k))
            .unwrap();
        (n.local.w, n.local.h)
    };
    assert_eq!(find_rect(&rt, "editor"), find_rect(&cold, "editor"));
    let narrow_rect = find_rect(&rt, "narrow");
    assert_eq!(narrow_rect, find_rect(&cold, "narrow"));
    assert!(
        narrow_rect.0 > 120.0,
        "automatic min-content width must still expand for long unbroken word"
    );
}
