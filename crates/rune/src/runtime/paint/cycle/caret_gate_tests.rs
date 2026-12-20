//! Cross-platform tests verifying `PaintState::native_carets` is decoupled from
//! `PaintState::native_dot_cycles` so spinners stay on Core Animation while carets remain on GPU.

#[cfg(feature = "text-edit")]
#[test]
fn native_dot_cycles_keeps_spinners_offloaded_while_carets_stay_on_gpu() {
    use crate::platform::caret_blink::CaretBlinkTiming;
    use crate::{
        Color, Cx, Cycle, DotCycle, DotCycleDot, El, Env, Runtime, TextEdit, TextStyle, el,
        text_input,
    };

    const INK: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
    const STOPS: &[(f32, f32)] = &[(0.0, 1.0), (0.5, 0.2), (1.0, 1.0)];
    const DOTS: &[DotCycleDot] = &[
        DotCycleDot {
            x: 2.0,
            y: 2.0,
            size: 2.0,
            radius: 0.48,
            still: 0.5,
            cycle: Some(Cycle { period: 1.8, phase: 0.0, stops: STOPS, still: 0.5, fps: 30.0 }),
        },
        DotCycleDot { x: 8.0, y: 8.0, size: 2.0, radius: 0.48, still: 0.64, cycle: None },
    ];
    struct S { edit: TextEdit }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        el().key("root").size(240.0, 60.0)
            .child(
                el().key("spin").absolute(0.0, 0.0).size(16.0, 16.0).pixel_snap(false)
                    .dot_cycle(DotCycle {
                        view: 16.0,
                        color: Color::WHITE,
                        fps: 30.0,
                        dots: DOTS,
                        essential: false,
                    }),
            )
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("field").label("field").absolute(40.0, 0.0).size(160.0, 32.0)
                    .caret(INK, Color { r: 0.2, g: 0.4, b: 0.9, a: 0.3 })
                    .caret_blink(true)
                    .on_edit(|s: &mut S| &mut s.edit),
            )
    }

    let mut edit = TextEdit::new("hi");
    edit.focused = true;
    let mut rt = Runtime::new(S { edit }, view, (240.0, 60.0), Env::new(true, 1.0));
    rt.core_mut().host.window_focused = Some(true);
    rt.core_mut().set_system_caret_blink(Some(CaretBlinkTiming { on: 0.56, off: 0.56 }));
    assert!(!rt.core().paint.native_carets, "native_carets must default to false");

    // Enabling native_dot_cycles alone offloads the spinner while keeping the caret on GPU.
    rt.core_mut().paint.set_native_dot_cycles(true);
    rt.frame(0.0);
    assert_eq!(rt.core().paint.host_dot_cycles().len(), 1);
    assert!(rt.core().paint.host_carets().is_empty());

    // Opting in via native_carets promotes the caret alongside the spinner.
    rt.core_mut().paint.set_native_carets(true);
    rt.frame(0.1);
    assert_eq!(rt.core().paint.host_dot_cycles().len(), 1);
    assert_eq!(rt.core().paint.host_carets().len(), 1);

    // Clearing native_carets demotes only the caret; the spinner remains offloaded.
    rt.core_mut().paint.set_native_carets(false);
    rt.frame(0.1);
    assert_eq!(rt.core().paint.host_dot_cycles().len(), 1);
    assert!(rt.core().paint.host_carets().is_empty());
}
