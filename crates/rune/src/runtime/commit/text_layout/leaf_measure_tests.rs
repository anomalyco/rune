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
