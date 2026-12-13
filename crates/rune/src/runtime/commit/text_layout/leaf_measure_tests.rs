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