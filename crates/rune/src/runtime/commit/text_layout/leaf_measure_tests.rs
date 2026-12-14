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