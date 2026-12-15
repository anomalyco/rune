use crate::{Color, Cx, El, Env, Runtime, TextStyle, col, text};

#[test]
fn slack_text_width_grow_and_shrink_keep_bit_exact_bounds_and_cull() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .w_full()
            .h_full()
            .padding(64.0)
            .child(
                text("Short slack text leaf")
                    .key("leaf")
                    .font(TextStyle::new(13.0, 400.0))
                    .color(Color::WHITE)
                    .w_full()
                    .truncate(),
            )
    }

    for scale in [1.0f32, 1.5f32] {
        let mut rt = Runtime::new((), view, (420.0, 200.0), Env::new(true, scale));
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);

        for (step, w) in [(1, 640.0f32), (2, 460.0f32), (3, 720.0f32)] {
            rt.set_viewport((w, 200.0), scale);
            rt.frame(f64::from(step) / 60.0);
            assert!(
                rt.core().paint.keep.last_slack_text_hits >= 1,
                "expected slack_text hit at scale {scale} width {w}"
            );
            assert_eq!(rt.core().paint.keep.check_mismatches, 0);
            assert_eq!(rt.core().paint.keep.verify_mismatches, 0);
        }
    }
}