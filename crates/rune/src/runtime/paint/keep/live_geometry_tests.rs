//! Strict `PaintKeep` reuse and parity tests for settled live and declarative animated geometry.

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;

use std::time::Duration;

use super::*;
use crate::{Color, Cx, El, Env, Live, Runtime, Spring, TextStyle, Tween, col, el, row, text};

fn assert_instances_eq(
    a: &[crate::render::Instance],
    b: &[crate::render::Instance],
    label: &str,
) {
    assert_eq!(a.len(), b.len(), "{label}: instance count mismatch");
    for (idx, (ia, ib)) in a.iter().zip(b).enumerate() {
        assert_eq!(ia.rect.map(f32::to_bits), ib.rect.map(f32::to_bits), "{label}[{idx}].rect");
        assert_eq!(ia.radii.map(f32::to_bits), ib.radii.map(f32::to_bits), "{label}[{idx}].radii");
        assert_eq!(ia.fill.map(f32::to_bits), ib.fill.map(f32::to_bits), "{label}[{idx}].fill");
        assert_eq!(ia.border.map(f32::to_bits), ib.border.map(f32::to_bits), "{label}[{idx}].border");
        assert_eq!(ia.params.map(f32::to_bits), ib.params.map(f32::to_bits), "{label}[{idx}].params");
        assert_eq!(ia.clip.map(f32::to_bits), ib.clip.map(f32::to_bits), "{label}[{idx}].clip");
        assert_eq!(ia.fade, ib.fade, "{label}[{idx}].fade");
        if ia.kind() == Some(crate::render::Kind::Glyph) && ia.radii[3] == 0.0 {
            assert_eq!(
                [ia.uv[2], ia.uv[3]].map(f32::to_bits),
                [ib.uv[2], ib.uv[3]].map(f32::to_bits),
                "{label}[{idx}].uv[2..4]",
            );
        } else {
            assert_eq!(ia.uv.map(f32::to_bits), ib.uv.map(f32::to_bits), "{label}[{idx}].uv");
        }
    }
}

fn assert_runtime_parity<S: 'static>(rt: &Runtime<S>, fresh: &Runtime<S>, label: &str) {
    assert_instances_eq(rt.instances(), fresh.instances(), label);
    let a = rt.core();
    let b = fresh.core();
    assert_eq!(a.tree.live_len(), b.tree.live_len(), "{label}: live node count");
    for (idx, ((sa, _), (sb, _))) in a.tree.walk_nodes().zip(b.tree.walk_nodes()).enumerate() {
        let da = a.paint.drawn.get(sa).copied().unwrap_or([0.0; 4]);
        let db = b.paint.drawn.get(sb).copied().unwrap_or([0.0; 4]);
        assert_eq!(da.map(f32::to_bits), db.map(f32::to_bits), "{label}: drawn[{idx}]");
    }
}

fn slot_of<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core()
        .tree
        .find_slot(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node key {key}"))
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    Opacity,
    OpacitySmooth,
    Offset,
    OffsetSmooth,
    Width,
    WidthSmooth,
    Height,
    WidthFrac,
    WidthFracSmooth,
    HeightFrac,
    AnimatedWidth,
    AnimatedHeight,
}

#[test]
fn settled_live_geometry_reuses_and_repaints_across_changes() {
    #[derive(Clone)]
    struct State {
        kind: Kind,
        beat: Live<Color>,
        scalar: Live<f32>,
        offset: Live<[f32; 2]>,
        decl: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let spring = Spring::new(0.16, 0.0);
        let base = row()
            .key("target")
            .size(120.0, 28.0)
            .fill(Color::srgb(0x3366b3));
        let target = match s.kind {
            Kind::Opacity => base.live_opacity(&s.scalar),
            Kind::OpacitySmooth => base.live_opacity(s.scalar.smooth(spring)),
            Kind::Offset => base.live_offset(&s.offset),
            Kind::OffsetSmooth => base.live_offset(s.offset.smooth(spring)),
            Kind::Width => base.live_width(&s.scalar),
            Kind::WidthSmooth => base.live_width(s.scalar.smooth(spring)),
            Kind::Height => base.live_height(&s.scalar),
            Kind::WidthFrac => base.live_w_frac(&s.scalar),
            Kind::WidthFracSmooth => base.live_w_frac(s.scalar.smooth(spring)),
            Kind::HeightFrac => base.live_h_frac(&s.scalar),
            Kind::AnimatedWidth => base.animated_width(s.decl, spring),
            Kind::AnimatedHeight => base.animated_height(s.decl, spring),
        };
        col()
            .key("root")
            .size(280.0, 160.0)
            .child(el().key("beat").size(12.0, 12.0).fill(Color::WHITE).live_fill(&s.beat))
            .child(
                col()
                    .key("wrapper")
                    .size(240.0, 100.0)
                    .child(
                        target
                            .child(el().key("dot").size(10.0, 10.0).fill(Color::WHITE))
                            .child(text("Row").font(TextStyle::new(11.0, 400.0)).color(Color::WHITE)),
                    )
                    .child(el().key("sibling").size(40.0, 10.0).fill(Color::srgb(0xcc4d4d))),
            )
    }

    let kinds = [
        (Kind::Opacity, 0.85, 0.4),
        (Kind::OpacitySmooth, 0.85, 0.4),
        (Kind::Offset, 0.0, 0.0),
        (Kind::OffsetSmooth, 0.0, 0.0),
        (Kind::Width, 120.0, 176.0),
        (Kind::WidthSmooth, 120.0, 176.0),
        (Kind::Height, 28.0, 52.0),
        (Kind::WidthFrac, 1.0, 0.5),
        (Kind::WidthFracSmooth, 1.0, 0.5),
        (Kind::HeightFrac, 1.0, 0.5),
        (Kind::AnimatedWidth, 120.0, 176.0),
        (Kind::AnimatedHeight, 28.0, 52.0),
    ];

    let env = Env::new(true, 1.0);
    for (kind, start, end) in kinds {
        for force_copy in [false, true] {
            let label = format!("{kind:?} copy={force_copy}");
            let make_state = |val: f32, off: [f32; 2], beat: Color| State {
                kind,
                beat: Live::new(beat),
                scalar: Live::new(val),
                offset: Live::new(off),
                decl: val,
            };
            let mut rt = Runtime::new(make_state(start, [0.0, 0.0], Color::WHITE), view, (280.0, 160.0), env);
            rt.set_paint_keep_strict(true);
            rt.set_paint_keep_copies(force_copy);
            let mut more = rt.frame(0.0);
            for _ in 0..60 {
                if !more {
                    break;
                }
                more = rt.frame(1.0 / 60.0);
                assert_eq!(rt.paint_keep_mismatches(), 0, "{label}: initial settle");
            }

            // Toggle beat through transparent so the frame repaints instead of patching in place.
            let mut beat_on = false;
            let mut pulse_beat = |rt: &mut Runtime<State>| {
                let c = if beat_on { Color::WHITE } else { Color::WHITE.alpha(0.0) };
                beat_on = !beat_on;
                rt.state.beat.set(c);
                rt.frame(1.0 / 60.0);
                c
            };

            let _ = pulse_beat(&mut rt);
            let wi = slot_of(&rt, "wrapper");
            let ti = slot_of(&rt, "target");
            {
                let k = rt.core().paint.keep.or_init();
                assert!(k.scan_flag(ti, SCAN_FITS), "{label}: target must pass static_ok");
                assert!(k.scan_flag(wi, SCAN_FITS), "{label}: wrapper must pass static_ok");
                if force_copy {
                    assert!(k.recs[wi].kept_copy(), "{label}: wrapper must be copied at rest");
                }
            }
            assert_eq!(rt.paint_keep_mismatches(), 0, "{label}: rest pulse");

            // Move the bound property and verify every frame through settle.
            let end_off = [18.0, 6.0];
            match kind {
                Kind::Offset | Kind::OffsetSmooth => {
                    rt.state.offset.set(end_off);
                }
                Kind::AnimatedWidth | Kind::AnimatedHeight => {
                    rt.update(|s, _| s.decl = end);
                }
                _ => {
                    rt.state.scalar.set(end);
                }
            }
            let mut more = rt.frame(1.0 / 60.0);
            assert_eq!(rt.paint_keep_mismatches(), 0, "{label}: move frame 0");
            if force_copy {
                let wi = slot_of(&rt, "wrapper");
                let ti = slot_of(&rt, "target");
                let k = rt.core().paint.keep.or_init();
                assert!(!k.recs[wi].kept_copy(), "{label}: wrapper must repaint when target moves");
                assert!(!k.recs[ti].kept_copy(), "{label}: target must repaint when it moves");
            }
            for step in 1..180 {
                if !more {
                    break;
                }
                more = rt.frame(1.0 / 60.0);
                assert_eq!(rt.paint_keep_mismatches(), 0, "{label}: move frame {step}");
            }
            assert!(!more, "{label}: animation did not settle within 180 frames");

            // Once settled, an unrelated frame reuses the wrapper subtree again and matches fresh.
            let beat_color = pulse_beat(&mut rt);
            assert_eq!(rt.paint_keep_mismatches(), 0, "{label}: post-settle pulse");
            if force_copy {
                let wi = slot_of(&rt, "wrapper");
                assert!(
                    rt.core().paint.keep.or_init().recs[wi].kept_copy(),
                    "{label}: wrapper must be copied again after settling",
                );
            }
            let final_off = if matches!(kind, Kind::Offset | Kind::OffsetSmooth) { end_off } else { [0.0, 0.0] };
            let mut fresh = Runtime::new(make_state(end, final_off, beat_color), view, (280.0, 160.0), env);
            fresh.frame(0.0);
            assert_runtime_parity(&rt, &fresh, &format!("{label}: final parity"));
        }
    }
}

#[test]
fn animated_height_auto_reuses_at_rest_and_invalidates_on_collapse_toggle() {
    #[derive(Clone)]
    struct State {
        beat: Live<Color>,
        open: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("root")
            .size(240.0, 180.0)
            .child(el().key("beat").size(10.0, 10.0).fill(Color::WHITE).live_fill(&s.beat))
            .child(
                col().key("wrapper").size(200.0, 140.0).child(
                    col()
                        .key("fold")
                        .w(160.0)
                        .animated_height_auto(s.open, Spring::new(0.14, 0.0))
                        .child(el().size(120.0, 32.0).fill(Color::srgb(0x4db366)))
                        .child(el().absolute(0.0, 36.0).size(80.0, 20.0).fill(Color::srgb(0xe68033))),
                ),
            )
    }

    let env = Env::new(true, 1.0);
    for force_copy in [false, true] {
        let mut rt = Runtime::new(State { beat: Live::new(Color::WHITE), open: false }, view, (240.0, 180.0), env);
        rt.set_paint_keep_strict(true);
        rt.set_paint_keep_copies(force_copy);
        rt.frame(0.0);

        let mut beat_on = false;
        let mut pulse_beat = |rt: &mut Runtime<State>| {
            let c = if beat_on { Color::WHITE } else { Color::WHITE.alpha(0.0) };
            beat_on = !beat_on;
            rt.state.beat.set(c);
            rt.frame(1.0 / 60.0);
            c
        };

        let _ = pulse_beat(&mut rt);
        assert_eq!(rt.paint_keep_mismatches(), 0, "copy={force_copy}: closed rest");
        if force_copy {
            assert!(rt.core().paint.keep.or_init().recs[slot_of(&rt, "wrapper")].kept_copy());
        }

        for open in [true, false] {
            rt.update(|s, _| s.open = open);
            let mut more = true;
            for step in 0..180 {
                if !more {
                    break;
                }
                more = rt.frame(1.0 / 60.0);
                assert_eq!(rt.paint_keep_mismatches(), 0, "copy={force_copy} open={open} step={step}");
            }
            assert!(!more, "copy={force_copy} open={open}: did not settle");

            // The first frame after `animated_height_auto` settles drains the `auto` size-restore
            // `SCAN_MOVED` invalidation; the next unrelated frame must copy `wrapper` directly.
            let first_beat = pulse_beat(&mut rt);
            assert_eq!(rt.paint_keep_mismatches(), 0, "copy={force_copy} open={open}: settle drain");
            let mut fresh_first = Runtime::new(State { beat: Live::new(first_beat), open }, view, (240.0, 180.0), env);
            fresh_first.frame(0.0);
            assert_runtime_parity(&rt, &fresh_first, &format!("copy={force_copy} open={open}: drain parity"));

            let beat_color = pulse_beat(&mut rt);
            assert_eq!(rt.paint_keep_mismatches(), 0, "copy={force_copy} open={open}: settled pulse");
            if force_copy {
                assert!(
                    rt.core().paint.keep.or_init().recs[slot_of(&rt, "wrapper")].kept_copy(),
                    "copy={force_copy} open={open}: wrapper must be copied at rest",
                );
            }
            let mut fresh = Runtime::new(State { beat: Live::new(beat_color), open }, view, (240.0, 180.0), env);
            fresh.frame(0.0);
            assert_runtime_parity(&rt, &fresh, &format!("copy={force_copy} open={open}: parity"));
        }
    }
}

#[test]
fn excluded_live_bindings_stay_ineligible_for_paint_keep() {
    struct State {
        blur: Live<f32>,
        scale: Live<f32>,
        fill: Live<Color>,
        tw_op: Tween<f32>,
        tw_off: Tween<[f32; 2]>,
    }

    let mut rt = Runtime::new(
        State {
            blur: Live::new(0.0),
            scale: Live::new(1.0),
            fill: Live::new(Color::WHITE),
            tw_op: Tween::linear(0.2, 0.9, Duration::from_millis(400)),
            tw_off: Tween::linear([0.0, 0.0], [10.0, 0.0], Duration::from_millis(400)),
        },
        |s, _| {
            col()
                .size(200.0, 200.0)
                .child(el().key("blur").size(20.0, 20.0).fill(Color::WHITE).live_blur(&s.blur))
                .child(el().key("scale").size(20.0, 20.0).fill(Color::WHITE).live_scale(&s.scale))
                .child(
                    el().key("smooth-fill")
                        .size(20.0, 20.0)
                        .fill(Color::WHITE)
                        .live_fill(s.fill.smooth(Spring::new(0.2, 0.0))),
                )
                .child(el().key("tween-op").size(20.0, 20.0).fill(Color::WHITE).live_opacity(&s.tw_op))
                .child(el().key("tween-off").size(20.0, 20.0).fill(Color::WHITE).live_offset(&s.tw_off))
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let k = rt.core().paint.keep.or_init();
    for key in ["blur", "scale", "smooth-fill", "tween-op", "tween-off"] {
        let i = slot_of(&rt, key);
        assert!(!k.scan_flag(i, SCAN_FITS), "{key} must remain excluded from static_ok");
    }
}

#[test]
fn offscreen_live_w_frac_expansion_is_not_skipped() {
    #[derive(Clone)]
    struct State {
        beat: Live<Color>,
        frac: Live<f32>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(120.0, 80.0)
            .child(el().key("beat").size(8.0, 8.0).fill(Color::WHITE).live_fill(&s.beat))
            .child(
                row()
                    .key("band")
                    .size(200.0, 40.0)
                    .child(el().size(140.0, 20.0))
                    .child(
                        el().key("expanded")
                            .size(40.0, 20.0)
                            .fill(Color::srgb(0x33cc80))
                            .live_w_frac(&s.frac),
                    ),
            )
    }

    let env = Env::new(true, 1.0);
    let mut rt = Runtime::new(State { beat: Live::new(Color::WHITE), frac: Live::new(4.0) }, view, (120.0, 80.0), env);
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    rt.state.beat.set(Color::WHITE.alpha(0.0));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);

    let mut fresh = Runtime::new(
        State { beat: Live::new(Color::WHITE.alpha(0.0)), frac: Live::new(4.0) },
        view,
        (120.0, 80.0),
        env,
    );
    fresh.frame(0.0);
    assert_runtime_parity(&rt, &fresh, "expanded live_w_frac");
}
