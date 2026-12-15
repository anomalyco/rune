use super::super::layout_shift_tests::{assert_triple_parity, make_triple, rgb, step_triple};
use crate::{Cx, El, ScrollSpec, col, el};

#[test]
fn suite4_sticky_header_viewport_resize_with_right_pinned_handle_preserves_sticky_frame() {
    fn sticky_resize_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("sticky-shell")
            .w_full()
            .h_full()
            .child(
                col()
                    .key("sticky-vp")
                    .w_full()
                    .h_full()
                    .scroll(ScrollSpec::default())
                    .child(
                        col()
                            .key("sticky-content")
                            .w_full()
                            .child(
                                el().key("sticky-header")
                                    .w_full()
                                    .h(36.0)
                                    .fill(rgb(0.18, 0.24, 0.34))
                                    .sticky_top(0.0),
                            )
                            .child(
                                el().key("sticky-body")
                                    .w_full()
                                    .h(600.0)
                                    .fill(rgb(0.10, 0.12, 0.16)),
                            ),
                    )
                    .child(
                        el().key("resize-handle")
                            .pin(None, Some(0.0), Some(0.0), Some(0.0))
                            .w(12.0)
                            .fill(rgb(0.42, 0.56, 0.82))
                            .child(
                                el().key("resize-grip")
                                    .size(4.0, 24.0)
                                    .fill(rgb(0.85, 0.90, 0.96)),
                            ),
                    ),
            )
            .child(
                el().key("outer-right-handle")
                    .pin(None, Some(12.0), Some(4.0), None)
                    .size(16.0, 32.0)
                    .fill(rgb(0.50, 0.62, 0.88)),
            )
    }

    let mut rts = make_triple((), sticky_resize_view, (800.0, 300.0), 1.0, true);
    for r in &mut rts {
        r.set_viewport((600.0, 300.0), 1.0);
    }
    step_triple(&mut rts, 1.0 / 60.0);
    assert_triple_parity(&rts, "suite4-sticky-viewport-resize-800-to-600");
    assert_eq!(
        rts[1].scroll.sticky_frame, rts[2].scroll.sticky_frame,
        "copied and fresh sticky_frame tables must match after 800 -> 600 pt resize"
    );
}
