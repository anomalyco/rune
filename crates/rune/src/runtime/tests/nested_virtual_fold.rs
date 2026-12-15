use super::*;
use std::borrow::Cow;

const VIEWPORT: (f32, f32) = (400.0, 320.0);
const DT: f64 = 1.0 / 120.0;
const TOL: f32 = 1.0 / 16.0;
const FOLD_SPRING: Spring = Spring::new(0.18, 0.0);
const CLOSED_INNER_H: f32 = 96.0 * 28.0;
const OPEN_INNER_H: f32 = CLOSED_INNER_H + 144.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OuterMode {
    FoldGlide,
    ArrivesWhole,
}

#[derive(Clone, Copy, Debug)]
struct MatrixSample {
    group_h: f32,
    inner_h: f32,
    s95_y: f32,
    footer_y: f32,
    pinned: bool,
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

fn sample_matrix<S: 'static>(rt: &Runtime<S>) -> MatrixSample {
    let els = rt.elements();
    let find = |key: &str| {
        els.iter()
            .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
            .unwrap_or_else(|| panic!("missing element {key:?}"))
            .rect
    };
    MatrixSample {
        group_h: find("group")[3],
        inner_h: find("inner")[3],
        s95_y: find("s95")[1],
        footer_y: find("footer")[1],
        pinned: rt.scroll_pinned("scroll").expect("scroll viewport"),
    }
}

struct MatrixState {
    open: bool,
    mode: OuterMode,
    virtualized: bool,
}

fn matrix_view(s: &MatrixState, _: &mut Cx<MatrixState>) -> El {
    let open = s.open;
    let inner = col().key("inner").w_full().growth(GrowthSpec::default());
    let inner = if s.virtualized {
        inner.virtual_rows(
            96,
            28.0,
            |_: &MatrixState, i| Cow::Owned(format!("s{i}")),
            move |_: &MatrixState, i| {
                if i == 94 {
                    el().w_full()
                        .h(if open { 172.0 } else { 28.0 })
                        .fold_glide(FOLD_SPRING)
                } else {
                    el().w_full().h(28.0)
                }
            },
        )
    } else {
        inner.children((0..96).map(|i| {
            let row = el().key(format!("s{i}")).w_full();
            if i == 94 {
                row.h(if open { 172.0 } else { 28.0 })
                    .fold_glide(FOLD_SPRING)
            } else {
                row.h(28.0)
            }
        }))
    };

    let group = col().key("group").w_full().child(inner);
    let group = match s.mode {
        OuterMode::FoldGlide => group.fold_glide(FOLD_SPRING),
        OuterMode::ArrivesWhole => group.arrives_whole(),
    };
    let outer_spec = match s.mode {
        OuterMode::FoldGlide => GrowthSpec::default(),
        OuterMode::ArrivesWhole => GrowthSpec { spring: FOLD_SPRING, ..GrowthSpec::default() },
    };
    let outer = col()
        .key("outer")
        .w_full()
        .growth(outer_spec)
        .children([group, el().key("footer").w_full().h(40.0)]);

    col()
        .key("scroll")
        .size(VIEWPORT.0, VIEWPORT.1)
        .scroll(ScrollSpec { stick_bottom: true })
        .child(outer)
}

fn assert_matrix_phase(
    label: &str,
    frames: &[MatrixSample],
    opening: bool,
    target_h: f32,
) {
    let mut intermediate_steps = 0usize;
    for (f, s) in frames.iter().enumerate() {
        assert!(s.pinned, "{label} frame {f}: viewport unpinned");
        assert!(
            (s.group_h - s.inner_h).abs() <= TOL,
            "{label} frame {f}: group_h={} diverged from inner_h={}",
            s.group_h,
            s.inner_h,
        );
        assert!(
            (s.s95_y - 252.0).abs() <= TOL,
            "{label} frame {f}: s95_y={} displaced from 252.0",
            s.s95_y,
        );
        assert!(
            (s.footer_y - 280.0).abs() <= TOL,
            "{label} frame {f}: footer_y={} displaced from 280.0",
            s.footer_y,
        );
    }
    for (f, w) in frames.windows(2).enumerate() {
        if opening {
            assert!(
                w[1].inner_h >= w[0].inner_h - 1e-4 && w[1].group_h >= w[0].group_h - 1e-4,
                "{label} frame {f}: non-monotonic open inner {} -> {}, group {} -> {}",
                w[0].inner_h,
                w[1].inner_h,
                w[0].group_h,
                w[1].group_h,
            );
            if w[1].inner_h > w[0].inner_h + 1e-3
                && w[1].inner_h > CLOSED_INNER_H + 0.5
                && w[1].inner_h < OPEN_INNER_H - 0.5
            {
                intermediate_steps += 1;
            }
        } else {
            assert!(
                w[1].inner_h <= w[0].inner_h + 1e-4 && w[1].group_h <= w[0].group_h + 1e-4,
                "{label} frame {f}: non-monotonic close inner {} -> {}, group {} -> {}",
                w[0].inner_h,
                w[1].inner_h,
                w[0].group_h,
                w[1].group_h,
            );
            if w[1].inner_h < w[0].inner_h - 1e-3
                && w[1].inner_h < OPEN_INNER_H - 0.5
                && w[1].inner_h > CLOSED_INNER_H + 0.5
            {
                intermediate_steps += 1;
            }
        }
    }
    assert!(
        intermediate_steps >= 10,
        "{label}: expected >= 10 strictly monotonic intermediate heights, got {intermediate_steps}",
    );
    let last = frames.last().expect("recorded frames");
    assert!(
        (last.group_h - target_h).abs() <= TOL && (last.inner_h - target_h).abs() <= TOL,
        "{label}: expected settled target {target_h}, got group={} inner={}",
        last.group_h,
        last.inner_h,
    );
}

fn run_matrix_case(mode: OuterMode, virtualized: bool, scale: f32) -> (Vec<MatrixSample>, Vec<MatrixSample>) {
    let mut rt = Runtime::new(
        MatrixState { open: false, mode, virtualized },
        matrix_view,
        VIEWPORT,
        Env::new(true, scale),
    );
    rt.frame(0.0);
    for _ in 0..90 {
        rt.frame(DT);
    }
    assert!(!rt.animating, "{mode:?} virtualized={virtualized} scale={scale}: initial settle");
    let init = sample_matrix(&rt);
    assert!(init.pinned);
    assert!((init.group_h - CLOSED_INNER_H).abs() <= TOL);
    assert!((init.inner_h - CLOSED_INNER_H).abs() <= TOL);
    assert!((init.s95_y - 252.0).abs() <= TOL);
    assert!((init.footer_y - 280.0).abs() <= TOL);

    rt.update(|s, tx| {
        s.open = true;
        tx.animated();
    });
    let mut open_frames = Vec::with_capacity(121);
    rt.frame(0.0);
    open_frames.push(sample_matrix(&rt));
    for _ in 0..120 {
        rt.frame(DT);
        open_frames.push(sample_matrix(&rt));
    }
    assert_matrix_phase(
        &format!("open {mode:?} virtualized={virtualized} scale={scale}"),
        &open_frames,
        true,
        OPEN_INNER_H,
    );
    assert!(!rt.animating, "open {mode:?} virtualized={virtualized} scale={scale}: must settle");

    rt.update(|s, tx| {
        s.open = false;
        tx.animated();
    });
    let mut close_frames = Vec::with_capacity(121);
    rt.frame(0.0);
    close_frames.push(sample_matrix(&rt));
    for _ in 0..120 {
        rt.frame(DT);
        close_frames.push(sample_matrix(&rt));
    }
    assert_matrix_phase(
        &format!("close {mode:?} virtualized={virtualized} scale={scale}"),
        &close_frames,
        false,
        CLOSED_INNER_H,
    );
    assert!(!rt.animating, "close {mode:?} virtualized={virtualized} scale={scale}: must settle");

    (open_frames, close_frames)
}

#[test]
fn bottom_pinned_nested_virtual_fold_open_and_close_preserve_sibling_across_outer_modes() {
    for mode in [OuterMode::FoldGlide, OuterMode::ArrivesWhole] {
        for scale in [1.0_f32, 1.8125_f32] {
            let (eager_open, eager_close) = run_matrix_case(mode, false, scale);
            let (virt_open, virt_close) = run_matrix_case(mode, true, scale);
            for (phase, eager, virt) in [
                ("open", &eager_open, &virt_open),
                ("close", &eager_close, &virt_close),
            ] {
                assert_eq!(virt.len(), eager.len(), "{phase} {mode:?} scale={scale}");
                for (f, (e, v)) in eager.iter().zip(virt.iter()).enumerate() {
                    assert_eq!(v.pinned, e.pinned, "{phase} {mode:?} scale={scale} frame {f}: pinned");
                    assert!(
                        (v.group_h - e.group_h).abs() <= TOL,
                        "{phase} {mode:?} scale={scale} frame {f}: group_h virt={} eager={}",
                        v.group_h,
                        e.group_h,
                    );
                    assert!(
                        (v.inner_h - e.inner_h).abs() <= TOL,
                        "{phase} {mode:?} scale={scale} frame {f}: inner_h virt={} eager={}",
                        v.inner_h,
                        e.inner_h,
                    );
                    assert!(
                        (v.s95_y - e.s95_y).abs() <= TOL,
                        "{phase} {mode:?} scale={scale} frame {f}: s95_y virt={} eager={}",
                        v.s95_y,
                        e.s95_y,
                    );
                    assert!(
                        (v.footer_y - e.footer_y).abs() <= TOL,
                        "{phase} {mode:?} scale={scale} frame {f}: footer_y virt={} eager={}",
                        v.footer_y,
                        e.footer_y,
                    );
                }
            }
        }
    }
}

#[test]
fn pinned_fixed_height_outer_fold_still_glides_inner_virtual_fold() {
    const KEYS: [&str; 4] = ["s92", "s93", "s94", "s95"];

    fn view(open: &bool, _: &mut Cx<bool>) -> El {
        let open = *open;
        let inner = col()
            .key("inner")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                KEYS.len(),
                28.0,
                |_: &bool, i| Cow::Borrowed(KEYS[i]),
                move |_: &bool, i| {
                    if i == 2 {
                        el().w_full()
                            .h(if open { 172.0 } else { 28.0 })
                            .fold_glide(FOLD_SPRING)
                    } else {
                        el().w_full().h(28.0)
                    }
                },
            );
        let group = col()
            .key("group")
            .w_full()
            .h(280.0)
            .fold_glide(FOLD_SPRING)
            .child(inner);
        let outer = col()
            .key("outer")
            .w_full()
            .growth(GrowthSpec::default())
            .children([
                el().key("above").w_full().h(400.0),
                group,
                el().key("footer").w_full().h(40.0),
            ]);
        col()
            .key("scroll")
            .size(VIEWPORT.0, VIEWPORT.1)
            .scroll(ScrollSpec { stick_bottom: true })
            .child(outer)
    }

    let mut rt = Runtime::new(false, view, VIEWPORT, Env::new(true, 1.0));
    rt.frame(0.0);
    for _ in 0..90 {
        rt.frame(DT);
    }
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));
    assert!((rect_of(&rt, "group")[3] - 280.0).abs() <= TOL);
    assert!((rect_of(&rt, "s94")[3] - 28.0).abs() <= TOL);

    for (opening, target) in [(true, 172.0_f32), (false, 28.0_f32)] {
        let start = if opening { 28.0_f32 } else { 172.0_f32 };
        rt.update(|open, tx| {
            *open = opening;
            tx.animated();
        });
        rt.frame(0.0);
        let mut hs = vec![rect_of(&rt, "s94")[3]];
        assert!(
            (hs[0] - start).abs() <= TOL,
            "opening={opening}: must not snap on frame 0 (got {})",
            hs[0],
        );
        for _ in 0..120 {
            rt.frame(DT);
            assert_eq!(rt.scroll_pinned("scroll"), Some(true));
            assert!((rect_of(&rt, "group")[3] - 280.0).abs() <= TOL);
            hs.push(rect_of(&rt, "s94")[3]);
        }
        let steps = hs
            .windows(2)
            .filter(|w| {
                if opening {
                    w[1] > w[0] + 1e-3 && w[1] > 28.5 && w[1] < 171.5
                } else {
                    w[1] < w[0] - 1e-3 && w[1] < 171.5 && w[1] > 28.5
                }
            })
            .count();
        assert!(
            steps >= 10,
            "opening={opening}: expected >= 10 intermediate heights, got {steps}: {hs:?}",
        );
        assert!(
            (hs.last().copied().expect("recorded frames") - target).abs() <= TOL,
            "opening={opening}: expected settled {target}, got {:?}",
            hs.last(),
        );
        assert!(!rt.animating, "opening={opening}: must settle");
    }
}

#[test]
fn detached_scroll_snaps_new_fold_row_even_inside_moving_outer_fold() {
    struct State {
        outer_open: bool,
        inserted: bool,
        version: u64,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let inserted = s.inserted;
        let count = if inserted { 17 } else { 16 };
        let inner = col()
            .key("inner")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                count,
                28.0,
                move |_: &State, i| {
                    if inserted && i == 1 {
                        Cow::Borrowed("inserted")
                    } else {
                        let idx = if inserted && i > 1 { i - 1 } else { i };
                        Cow::Owned(format!("r{idx}"))
                    }
                },
                move |_: &State, i| {
                    if inserted && i == 1 {
                        el().w_full().h(72.0).fold_glide(FOLD_SPRING)
                    } else {
                        el().w_full().h(28.0)
                    }
                },
            )
            .virtual_rows_version(s.version);

        let group = col()
            .key("group")
            .w_full()
            .fold_glide(FOLD_SPRING)
            .child(inner)
            .child(el().key("expander").w_full().h(if s.outer_open { 240.0 } else { 0.0 }));

        let outer = col()
            .key("outer")
            .w_full()
            .growth(GrowthSpec::default())
            .children([
                el().key("above").w_full().h(400.0),
                group,
                el().key("footer").w_full().h(400.0),
            ]);

        col()
            .key("scroll")
            .size(VIEWPORT.0, VIEWPORT.1)
            .scroll(ScrollSpec { stick_bottom: true })
            .child(outer)
    }

    let mut rt = Runtime::new(
        State { outer_open: false, inserted: false, version: 0 },
        view,
        VIEWPORT,
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 360.0));
    for _ in 0..4 {
        rt.frame(DT);
    }
    assert_eq!(rt.scroll_pinned("scroll"), Some(false), "scroll must start detached");

    rt.update(|s, tx| {
        s.outer_open = true;
        tx.animated();
    });
    for _ in 0..3 {
        rt.frame(DT);
    }
    let group_id = rt.node("scroll/outer/group").expect("group node").id;
    assert!(rt.motion.grows[&group_id].moving(), "outer fold must be mid-flight");
    assert_eq!(rt.scroll_pinned("scroll"), Some(false), "scroll must stay detached");

    rt.update(|s, tx| {
        s.inserted = true;
        s.version += 1;
        tx.animated();
    });
    rt.frame(0.0);

    let inserted_id = rt.node("scroll/outer/group/inner/inserted").expect("inserted node").id;
    let track = rt.motion.grows[&inserted_id];
    assert!(
        (track.h - 72.0).abs() <= 1e-3 && !track.moving(),
        "new fold row under detached scroll must snap to target height on frame 0, got {track:?}",
    );
    let h = rect_of(&rt, "inserted")[3];
    assert!(
        (h - 72.0).abs() <= TOL,
        "new fold row rect must land at 72.0 pt on frame 0, got {h}",
    );
}
