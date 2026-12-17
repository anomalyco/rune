#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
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
                rt.core().paint.keep.or_init().last_slack_text_hits >= 1,
                "expected slack_text hit at scale {scale} width {w}"
            );
            assert_eq!(rt.core().paint.keep.or_init().check_mismatches, 0);
            assert_eq!(rt.core().paint.keep.or_init().verify_mismatches, 0);
        }
    }
}

#[test]
fn slack_text_fractional_scale_and_offset_match_fresh_shift_rec_bits() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .w_full()
            .h_full()
            .pl(36.3)
            .pr(36.3)
            .pt(0.2)
            .child(
                text("Short slack text leaf")
                    .key("leaf")
                    .font(TextStyle::new(13.0, 400.0))
                    .color(Color::WHITE)
                    .w_full()
                    .truncate(),
            )
    }

    for scale in [1.0f32, 1.25, 1.5, 2.0] {
        let mut strict = Runtime::new((), view, (420.0, 200.0), Env::new(true, scale));
        let mut copied = Runtime::new((), view, (420.0, 200.0), Env::new(true, scale));
        let mut fresh = Runtime::new((), view, (420.0, 200.0), Env::new(true, scale));
        strict.frame(0.0);
        copied.frame(0.0);
        fresh.frame(0.0);
        strict.set_paint_keep_strict(true);
        copied.set_paint_keep_copies(true);

        for (step, w) in [(1, 640.0f32), (2, 460.0f32), (3, 720.0f32)] {
            let t = f64::from(step) / 60.0;
            strict.set_viewport((w, 200.0), scale);
            copied.set_viewport((w, 200.0), scale);
            fresh.set_viewport((w, 200.0), scale);
            strict.frame(t);
            copied.frame(t);
            fresh.core_mut().paint.keep.or_insert().off_once = true;
            fresh.frame(t);

            assert!(
                strict.core().paint.keep.or_init().last_slack_text_hits >= 1,
                "expected strict slack_text hit at scale {scale} width {w}",
            );
            assert!(
                copied.core().paint.keep.or_init().last_slack_text_hits >= 1,
                "expected copy slack_text hit at scale {scale} width {w}",
            );
            assert_eq!(strict.core().paint.keep.or_init().check_mismatches, 0);
            assert_eq!(strict.core().paint.keep.or_init().verify_mismatches, 0);

            let c_idx = copied
                .core()
                .tree
                .nodes
                .iter()
                .position(|n| n.key.as_deref() == Some("leaf"))
                .expect("leaf node in copied");
            let f_idx = fresh
                .core()
                .tree
                .nodes
                .iter()
                .position(|n| n.key.as_deref() == Some("leaf"))
                .expect("leaf node in fresh");
            let csr = copied.core().paint.keep.or_init().shift[c_idx];
            let fsr = fresh.core().paint.keep.or_init().shift[f_idx];
            assert_eq!(
                csr.bounds.map(f32::to_bits),
                fsr.bounds.map(f32::to_bits),
                "scale={scale} w={w}: ShiftRec.bounds mismatch: {:?} vs {:?}",
                csr.bounds,
                fsr.bounds,
            );
            assert_eq!(
                csr.cull.map(f32::to_bits),
                fsr.cull.map(f32::to_bits),
                "scale={scale} w={w}: ShiftRec.cull mismatch: {:?} vs {:?}",
                csr.cull,
                fsr.cull,
            );
            assert_eq!(csr.flags, fsr.flags, "scale={scale} w={w}: ShiftRec.flags mismatch");
            assert_eq!(
                csr.contain, fsr.contain,
                "scale={scale} w={w}: ShiftRec.contain mismatch",
            );
        }
    }
}