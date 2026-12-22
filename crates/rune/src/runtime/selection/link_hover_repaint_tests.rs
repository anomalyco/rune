use rune_runtime::runtime::paint::spatial::with_spatial_nodes_enabled;

use crate::render::Kind;
use crate::text::LinkPaint;
use crate::{Color, Cx, El, Env, Link, Runtime, ScrollSpec, TextStyle, col, el, text};

const HOV_UL: Color = Color { r: 1.0, g: 0.0, b: 1.0, a: 1.0 };

fn has_hover_underline<S: 'static>(rt: &Runtime<S>) -> bool {
    rt.core().instances.iter().any(|inst| {
        inst.kind() == Some(Kind::Rect)
            && inst.fill[0] > 0.9
            && inst.fill[1] < 0.05
            && inst.fill[2] > 0.9
            && inst.fill[3] > 0.9
            && inst.rect[2] > 0.0
            && inst.rect[3] > 0.0
    })
}

fn node_index_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
}

fn link_center<S: 'static>(rt: &Runtime<S>, key: &str, link_idx: usize) -> (f32, f32) {
    let i = node_index_by_key(rt, key);
    let r = rt.core().link_boxes_for(i, link_idx, rt.core().drawn_box(i))[0].1;
    ((r[0] + r[2]) * 0.5, (r[1] + r[3]) * 0.5)
}

fn set_scroll_y<S: 'static>(rt: &mut Runtime<S>, key: &str, y: f64) {
    let i = node_index_by_key(rt, key);
    let id = rt.core().tree.nodes[i].id;
    rt.core_mut()
        .scroll
        .scrolls
        .get_mut(&id)
        .unwrap_or_else(|| panic!("missing scroll state {key:?}"))
        .offset = y;
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..60 {
        if !rt.frame(1.0 / 60.0) {
            return;
        }
    }
    panic!("runtime never settled");
}

#[test]
fn post_build_hovered_link_change_repaints_without_handler_or_hover_group() {
    #[derive(Default)]
    struct State {
        cover: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().size(240.0, 120.0).child(
            col()
                .key("vp")
                .size(240.0, 120.0)
                .scroll(ScrollSpec::default())
                .child(el().key("spacer").size(240.0, 40.0).shrink_by(0.0))
                .child(
                    text("Open docs here.")
                        .key("p")
                        .font(TextStyle::new(14.0, 400.0).lh(20.0))
                        .color(Color::WHITE)
                        .w(200.0)
                        .shrink_by(0.0)
                        .link(
                            Link::new(5..9, "https://example.com/docs")
                                .hover(LinkPaint::new().underline(HOV_UL)),
                        ),
                )
                .child(el().key("tail").size(240.0, 240.0).shrink_by(0.0)),
        );
        if s.cover {
            root = root.child(el().key("cover").absolute(0.0, 0.0).size(240.0, 120.0).hit());
        }
        root
    }

    with_spatial_nodes_enabled(false, || {
        let mut rt = Runtime::new(State::default(), view, (240.0, 120.0), Env::new(true, 1.0));
        rt.frame(0.0);
        settle(&mut rt);

        let p_id = rt.core().tree.nodes[node_index_by_key(&rt, "p")].id;
        let (lx, ly) = link_center(&rt, "p", 0);
        rt.pointer_move(lx, ly - 30.0);
        settle(&mut rt);
        assert_eq!(rt.core().hovered_link(), None);
        assert!(!has_hover_underline(&rt));

        // Scroll the link under the stationary pointer without on_link_hover or hover_group.
        set_scroll_y(&mut rt, "vp", 30.0);
        assert!(
            rt.frame(1.0 / 60.0),
            "post-build hovered link enter must request a follow-up frame"
        );
        assert!(rt.core().paint.repaint_pending);
        assert!(rt.core().stale());
        assert_eq!(rt.core().hovered_link(), Some((p_id, 0)));

        let skips_before = rt.core().idle_skip_counts().0;
        assert!(
            !rt.frame(1.0 / 60.0),
            "follow-up repaint must settle without spinning"
        );
        assert!(!rt.core().paint.repaint_pending);
        assert_eq!(
            rt.core().idle_skip_counts().0,
            skips_before,
            "follow-up repaint must not be skipped by a stale IdlePaintStamp"
        );
        assert!(
            has_hover_underline(&rt),
            "hover underline must paint on the follow-up frame"
        );

        // Cover the hovered link with a hit-catching sibling so hover leaves post-build.
        rt.update(|s, tx| {
            s.cover = true;
            tx.instant();
        });
        assert!(
            rt.frame(1.0 / 60.0),
            "covering a hovered link post-build must request a follow-up frame"
        );
        assert!(rt.core().paint.repaint_pending);
        assert_eq!(rt.core().hovered_link(), None);

        let cover_skips = rt.core().idle_skip_counts().0;
        assert!(
            !rt.frame(1.0 / 60.0),
            "cover follow-up repaint must settle without spinning (repaint={}, hovered_link={:?}, ul={})",
            rt.core().paint.repaint_pending,
            rt.core().hovered_link(),
            has_hover_underline(&rt),
        );
        assert_eq!(
            rt.core().idle_skip_counts().0,
            cover_skips,
            "cover follow-up repaint must not be skipped by a stale IdlePaintStamp"
        );
        assert!(!rt.core().paint.repaint_pending);
        assert!(
            !has_hover_underline(&rt),
            "hover underline must clear after the follow-up repaint"
        );

        // Removing the cover restores the underline; scrolling away clears it.
        rt.update(|s, tx| {
            s.cover = false;
            tx.instant();
        });
        assert!(rt.frame(1.0 / 60.0));
        assert!(!rt.frame(1.0 / 60.0));
        assert!(has_hover_underline(&rt));

        set_scroll_y(&mut rt, "vp", 0.0);
        settle(&mut rt);
        assert_eq!(rt.core().hovered_link(), None);
        assert!(!has_hover_underline(&rt));
    });
}

#[test]
fn spatial_pure_scroll_hovered_link_change_repaints_cross_and_intra_node() {
    fn cross_node_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(240.0, 160.0)
            .scroll(ScrollSpec::default())
            .child(el().key("top").size(240.0, 48.0).shrink_by(0.0))
            .child(
                text("Open docs here.")
                    .key("p")
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .color(Color::WHITE)
                    .w(200.0)
                    .shrink_by(0.0)
                    .link(
                        Link::new(5..9, "https://example.com/docs")
                            .hover(LinkPaint::new().underline(HOV_UL)),
                    ),
            )
            .child(el().key("tail").size(240.0, 400.0).shrink_by(0.0))
    }

    fn intra_node_view(_: &(), _: &mut Cx<()>) -> El {
        const BODY: &str = "Line one plain\nLine two plain\nOpen docs here.\nLine four plain";
        let start = BODY.find("docs").expect("docs substring");
        col()
            .key("vp")
            .size(240.0, 160.0)
            .scroll(ScrollSpec::default())
            .child(
                text(BODY)
                    .key("para")
                    .selectable(true)
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .color(Color::WHITE)
                    .w(200.0)
                    .shrink_by(0.0)
                    .link(
                        Link::new(start..start + 4, "https://example.com/docs")
                            .hover(LinkPaint::new().underline(HOV_UL)),
                    ),
            )
            .child(el().key("tail").size(240.0, 400.0).shrink_by(0.0))
    }

    with_spatial_nodes_enabled(true, || {
        // Cross-node pure scroll: pointer moves from spacer onto a link node and back.
        let mut rt = Runtime::new((), cross_node_view, (240.0, 160.0), Env::new(true, 1.0));
        rt.frame(0.0);
        settle(&mut rt);
        assert!(rt.spatial_nodes().len() >= 2, "scrollport must use a spatial node");

        let p_id = rt.core().tree.nodes[node_index_by_key(&rt, "p")].id;
        let (lx, ly) = link_center(&rt, "p", 0);
        rt.pointer_move(lx, ly - 32.0);
        settle(&mut rt);
        assert!(rt.core().paint.spatial.pure_scroll_stamp.is_some());
        assert_eq!(rt.core().hovered_link(), None);
        assert!(!has_hover_underline(&rt));

        let fast0 = rt.core().paint.spatial.fast_scroll_hits;
        set_scroll_y(&mut rt, "vp", 32.0);
        assert!(
            rt.frame(1.0 / 60.0),
            "pure scroll onto link must request a follow-up repaint"
        );
        assert_eq!(rt.core().paint.spatial.fast_scroll_hits, fast0 + 1);
        assert!(rt.core().paint.repaint_pending);
        assert!(rt.core().paint.spatial.pure_scroll_stamp.is_none());
        assert_eq!(rt.core().hovered_link(), Some((p_id, 0)));
        assert!(!has_hover_underline(&rt));

        assert!(!rt.frame(1.0 / 60.0));
        assert_eq!(rt.core().paint.spatial.fast_scroll_hits, fast0 + 1);
        assert!(!rt.core().paint.repaint_pending);
        assert!(has_hover_underline(&rt));
        assert!(rt.core().paint.spatial.pure_scroll_stamp.is_some());

        set_scroll_y(&mut rt, "vp", 0.0);
        assert!(
            rt.frame(1.0 / 60.0),
            "pure scroll off link must request a follow-up repaint"
        );
        assert_eq!(rt.core().paint.spatial.fast_scroll_hits, fast0 + 2);
        assert!(rt.core().paint.repaint_pending);
        assert!(rt.core().paint.spatial.pure_scroll_stamp.is_none());
        assert_eq!(rt.core().hovered_link(), None);

        assert!(!rt.frame(1.0 / 60.0));
        assert!(!rt.core().paint.repaint_pending);
        assert!(!has_hover_underline(&rt));

        // Intra-node pure scroll: pointer.hovered stays on the same selectable paragraph.
        let mut intra = Runtime::new((), intra_node_view, (240.0, 160.0), Env::new(true, 1.0));
        intra.frame(0.0);
        settle(&mut intra);
        assert!(intra.spatial_nodes().len() >= 2, "scrollport must use a spatial node");

        let para_i = node_index_by_key(&intra, "para");
        let para_id = intra.core().tree.nodes[para_i].id;
        let para_path = intra.core().tree.nodes[para_i].path.clone();
        let (ix, iy) = link_center(&intra, "para", 0);
        let dy = 40.0_f32;
        intra.pointer_move(ix, iy - dy);
        settle(&mut intra);
        assert_eq!(intra.core().pointer.hovered.as_deref(), Some(para_path.as_str()));
        assert_eq!(intra.core().hovered_link(), None);
        assert!(intra.core().paint.spatial.pure_scroll_stamp.is_some());
        assert!(!has_hover_underline(&intra));

        let ifast0 = intra.core().paint.spatial.fast_scroll_hits;
        set_scroll_y(&mut intra, "vp", f64::from(dy));
        assert!(
            intra.frame(1.0 / 60.0),
            "intra-node pure scroll onto link must request a follow-up repaint"
        );
        assert_eq!(intra.core().paint.spatial.fast_scroll_hits, ifast0 + 1);
        assert_eq!(intra.core().pointer.hovered.as_deref(), Some(para_path.as_str()));
        assert_eq!(intra.core().hovered_link(), Some((para_id, 0)));
        assert!(intra.core().paint.repaint_pending);
        assert!(intra.core().paint.spatial.pure_scroll_stamp.is_none());

        assert!(!intra.frame(1.0 / 60.0));
        assert_eq!(intra.core().paint.spatial.fast_scroll_hits, ifast0 + 1);
        assert!(!intra.core().paint.repaint_pending);
        assert!(has_hover_underline(&intra));

        set_scroll_y(&mut intra, "vp", 0.0);
        assert!(
            intra.frame(1.0 / 60.0),
            "intra-node pure scroll off link must request a follow-up repaint"
        );
        assert_eq!(intra.core().paint.spatial.fast_scroll_hits, ifast0 + 2);
        assert_eq!(intra.core().pointer.hovered.as_deref(), Some(para_path.as_str()));
        assert_eq!(intra.core().hovered_link(), None);
        assert!(intra.core().paint.repaint_pending);

        assert!(!intra.frame(1.0 / 60.0));
        assert!(!intra.core().paint.repaint_pending);
        assert!(!has_hover_underline(&intra));
    });
}
