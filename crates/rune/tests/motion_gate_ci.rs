//! Fast PR CI integration tests for `rune::motion_gate` rules (`scroll-fight`, strict `0.25 px`
//! `pixel-jitter`, `pinned-tail-jitter`, and scale-aware `fold-header-overlap`). Runs in a
//! lightweight integration test target so `motion-check` stays well inside `ubuntu-latest` RAM.

#[path = "motion_gate_ci/ownership.rs"]
mod ownership;

use std::sync::Arc;

use rune::motion_gate::check::paint::{C_FILL, Paint};
use rune::motion_gate::{self, Recording, Run, ScrollSample, Snap, Track};
use rune::{Color, Cx, El, Env, Runtime, col, text};

const FLAG_SCROLLING: u8 = 2;
const FLAG_GROWING: u8 = 4;
const FLAG_TEXT: u8 = 32;
const FLAG_INK: u8 = 128;

fn kinds(rec: &Recording) -> Vec<&'static str> {
    motion_gate::check(rec).into_iter().map(|f| f.kind).collect()
}

fn make_snap(rect: [f32; 4], flags: u8) -> Snap {
    Snap {
        rect,
        vis: rect,
        text_rect: None,
        op: 1.0,
        scale: 1.0,
        flags,
        phase: f32::NAN,
        scrolled: [0.0; 2],
        stuck: 0.0,
        ..Snap::default()
    }
}

fn push_track(rec: &mut Recording, path: &str, parent: Option<usize>, role: &'static str, frames: Vec<(usize, Snap)>) -> usize {
    let idx = rec.tracks.len();
    rec.tracks.push(Track {
        path: path.to_owned(),
        parent,
        role,
        frames,
        text: None,
        words: Vec::new(),
        edits: Vec::new(),
        paint: Vec::new(),
        ..Track::default()
    });
    idx
}

#[test]
fn scroll_fight_catches_opposing_and_rapid_flip_and_ignores_delayed_reversal() {
    // 1. Opposing Δmax_y (+5) and Δoffset_y (-3) for 3 frames while pinned: caught.
    let mut r = Recording::new((400.0, 300.0), 120.0);
    r.frames = 40;
    for k in 0..40 {
        let (max_y, offset_y) = if k < 10 {
            (500.0, 500.0)
        } else if k < 14 {
            let d = (k - 9) as f32;
            (500.0 + 5.0 * d, 500.0 - 3.0 * d)
        } else {
            (520.0, 488.0)
        };
        r.scroll_tracks.push(vec![ScrollSample {
            path: "scroll".into(),
            offset_y,
            max_y,
            pinned: true,
            ..ScrollSample::default()
        }]);
    }
    assert!(kinds(&r).contains(&"scroll-fight"), "{:?}", motion_gate::check(&r));

    // 2. Rapid sign flip (+6 pt immediately followed by -6 pt within <= 0.5 s): caught.
    let mut flip = Recording::new((400.0, 300.0), 120.0);
    flip.frames = 40;
    for k in 0..40 {
        let off = if k < 10 {
            500.0
        } else if k < 16 {
            500.0 + (k - 9) as f32
        } else if k < 22 {
            506.0 - (k - 15) as f32
        } else {
            500.0
        };
        flip.scroll_tracks.push(vec![ScrollSample {
            path: "scroll".into(),
            offset_y: off,
            max_y: off,
            pinned: true,
            ..ScrollSample::default()
        }]);
    }
    assert!(kinds(&flip).contains(&"scroll-fight"), "{:?}", motion_gate::check(&flip));

    // 3. +250 pt followed by > 0.5 s idle (80 frames @ 120 Hz) then -25 pt: clean (uses cur_last_frame).
    let mut delayed = Recording::new((400.0, 300.0), 120.0);
    delayed.frames = 140;
    for k in 0..140 {
        let off = if k < 10 {
            500.0
        } else if k < 35 {
            500.0 + (k - 9) as f32 * 10.0
        } else if k < 115 {
            750.0
        } else if k < 120 {
            750.0 - (k - 114) as f32 * 5.0
        } else {
            725.0
        };
        delayed.scroll_tracks.push(vec![ScrollSample {
            path: "scroll".into(),
            offset_y: off,
            max_y: off,
            pinned: true,
            ..ScrollSample::default()
        }]);
    }
    assert!(!kinds(&delayed).contains(&"scroll-fight"), "{:?}", motion_gate::check(&delayed));
}

#[test]
fn pixel_jitter_enforces_strict_subpixel_stationary_text_threshold() {
    assert!(
        (motion_gate::rule("pixel-jitter") - 0.25).abs() < 1e-6,
        "pixel-jitter threshold must remain strict 0.25 px"
    );

    fn label_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(400.0, 200.0)
            .child(text("Steady row label").key("label").color(Color::WHITE))
    }

    let shift_track_glyph_y = |rec: &mut Recording, frame: usize, dy: f32| {
        let t = rec
            .tracks
            .iter_mut()
            .find(|t| t.path.ends_with("/label") || t.path == "label")
            .expect("label track");
        let p = t.paint[frame].as_mut().expect("paint snapshot");
        let g = p.glyph_px.as_mut().expect("glyph probe");
        g.bounds[1] += dy;
        g.bounds[3] += dy;
        g.origins = Arc::from(g.origins.iter().map(|&[x, y]| [x, y + dy]).collect::<Vec<_>>());
    };

    for scale in [1.25f32, 2.0] {
        // Baseline stationary run: 0 pixel-jitter findings.
        let mut clean = Run::new(Runtime::new((), label_view, (400.0, 200.0), Env::new(true, scale)), 60.0);
        clean.step_n(5);
        assert!(
            !kinds(&clean.rec).contains(&"pixel-jitter"),
            "scale={scale}: clean stationary text must pass"
        );

        // 1.00 px glyph shift on a stationary text label: caught.
        let mut one_px = Run::new(Runtime::new((), label_view, (400.0, 200.0), Env::new(true, scale)), 60.0);
        one_px.step_n(5);
        shift_track_glyph_y(&mut one_px.rec, 2, 1.0);
        assert!(
            kinds(&one_px.rec).contains(&"pixel-jitter"),
            "scale={scale}: 1.00 px stationary text jitter must be caught"
        );

        // Cumulative +0.18 px then +0.36 px stationary glyph drift: caught.
        let mut creep = Run::new(Runtime::new((), label_view, (400.0, 200.0), Env::new(true, scale)), 60.0);
        creep.step_n(5);
        shift_track_glyph_y(&mut creep.rec, 2, 0.18);
        shift_track_glyph_y(&mut creep.rec, 3, 0.36);
        assert!(
            kinds(&creep.rec).contains(&"pixel-jitter"),
            "scale={scale}: cumulative 0.36 px stationary text drift must be caught"
        );

        // Sub-threshold 0.15 px shift: passes cleanly.
        let mut sub = Run::new(Runtime::new((), label_view, (400.0, 200.0), Env::new(true, scale)), 60.0);
        sub.step_n(5);
        shift_track_glyph_y(&mut sub.rec, 2, 0.15);
        assert!(
            !kinds(&sub.rec).contains(&"pixel-jitter"),
            "scale={scale}: sub-threshold 0.15 px shift must pass"
        );
    }
}

#[test]
fn pinned_tail_jitter_catches_footer_jump_and_sibling_lurch_while_scrolling() {
    let make_pinned = |ys: &[f32], input_frame: Option<usize>| {
        let n = ys.len();
        let mut r = Recording::new((400.0, 600.0), 120.0);
        r.frames = n;
        r.start = 1;
        let vp_frames = (0..n).map(|k| (k, make_snap([0.0, 0.0, 400.0, 600.0], FLAG_INK))).collect();
        let vp = push_track(&mut r, "vp", None, "group", vp_frames);
        let row_frames = ys
            .iter()
            .enumerate()
            .map(|(k, &y)| {
                let flags = FLAG_INK | if k >= 5 { FLAG_SCROLLING } else { 0 };
                (k, make_snap([0.0, y, 400.0, 32.0], flags))
            })
            .collect();
        push_track(&mut r, "vp/row", Some(vp), "group", row_frames);
        if let Some(kf) = input_frame {
            r.inputs.push((kf, "toggle".into()));
        }
        for k in 0..n {
            r.scroll_tracks.push(vec![ScrollSample {
                path: "vp".into(),
                offset_y: 500.0 - (k as f32) * 4.0,
                max_y: 500.0 - (k as f32) * 4.0,
                pinned: true,
                ..ScrollSample::default()
            }]);
        }
        r
    };

    // 1. Pinned footer jumps +37 px on click frame and returns: caught while SCROLLING.
    let mut jump_ys = vec![540.0; 20];
    jump_ys[6] = 577.0;
    jump_ys[7] = 560.0;
    jump_ys[8] = 548.0;
    assert!(kinds(&make_pinned(&jump_ys, Some(6))).contains(&"pinned-tail-jitter"));

    // 2. Stationary sibling drifts -1.0 px and returns while SCROLLING: caught (>= 0.75 px).
    let mut jitter_ys = vec![400.0; 20];
    jitter_ys[8] = 399.0;
    jitter_ys[9] = 400.0;
    assert!(kinds(&make_pinned(&jitter_ys, None)).contains(&"pinned-tail-jitter"));

    // 3. Monotonic scroll movement while pinned: clean.
    let mono_ys: Vec<f32> = (0..20).map(|k| if k < 6 { 300.0 } else { 300.0 - (k - 5) as f32 * 8.0 }).collect();
    assert!(!kinds(&make_pinned(&mono_ys, Some(6))).contains(&"pinned-tail-jitter"));
}

#[test]
fn fold_header_overlap_catches_1px_sliver_at_2x_dpi_and_passes_clean_clip() {
    let make_fold = |body_vis: [f32; 4]| {
        let n = 12;
        let mut r = Recording::new((400.0, 600.0), 120.0);
        r.frames = n;
        let fold_frames = (0..n)
            .map(|k| (k, make_snap([0.0, 0.0, 400.0, 400.0 - (k as f32) * 20.0], FLAG_INK | FLAG_GROWING)))
            .collect();
        let fold = push_track(&mut r, "fold", None, "group", fold_frames);
        let hdr_frames = (0..n)
            .map(|k| {
                let mut s = make_snap([0.0, 28.0, 400.0, 28.0], FLAG_INK);
                s.stuck = 120.0;
                (k, s)
            })
            .collect();
        let hdr = push_track(&mut r, "fold/hdr", Some(fold), "group", hdr_frames);
        let body_frames = (0..n)
            .map(|k| {
                let rect = if k < 4 { [0.0, 60.0, 400.0, 18.0] } else { body_vis };
                let mut s = make_snap(rect, FLAG_INK | FLAG_TEXT);
                s.text_rect = Some(rect);
                (k, s)
            })
            .collect();
        push_track(&mut r, "fold/body", Some(fold), "text", body_frames);
        r.tracks[hdr].paint = (0..n)
            .map(|_| {
                let mut p = Paint::default();
                p.colors[C_FILL] = Color::WHITE;
                p.exact_px = Some([0.0, 56.0, 800.0, 112.0]); // 2x DPI
                Some(p)
            })
            .collect();
        r
    };

    // 1. 1.0 px (0.5 pt) sliver at 2x DPI peeking above opaque sticky header: caught.
    assert!(kinds(&make_fold([0.0, 27.5, 400.0, 0.5])).contains(&"fold-header-overlap"));

    // 2. Body cleanly clipped flush at header top (28.0 pt): clean.
    assert!(!kinds(&make_fold([0.0, 28.0, 400.0, 18.0])).contains(&"fold-header-overlap"));
}
#[test]
fn live_runtime_run_captures_frame_meta_action_contracts_drain_sleep_and_offline_json_replay() {
    use rune::Spring;
    use rune::motion_gate::{ActionContract, AnchorWitness, ExpectedEffect, check_json};

    #[derive(Default)]
    struct Disclosure {
        open: bool,
    }

    fn view(state: &Disclosure, _: &mut Cx<Disclosure>) -> El {
        let x = if state.open { 120.0 } else { 0.0 };
        let panel = col()
            .key("panel")
            .size(200.0, 48.0)
            .ml(x)
            .fill(Color::srgb(0x282d38))
            .motion(Spring::new(0.22, 0.0))
            .child(text("Toggle").key("toggle"));
        col().w_full().h_full().child(panel)
    }

    let rt = Runtime::new(Disclosure::default(), view, (400.0, 300.0), Env::new(true, 2.0));
    let mut run = Run::new(rt, 120.0);
    run.idle(0.5);
    run.step(); // frame 0: settled start
    run.watch_anchor(AnchorWitness::new("toggle", "panel/toggle"));
    let press_frame = run.rec.frames;
    run.act("tap-toggle", |rt| rt.update(|s, _| s.open = !s.open));
    run.expect_action(ActionContract::new(
        "tap-toggle",
        press_frame,
        36,
        ExpectedEffect::GeometryDelta {
            selector: "panel".into(),
            min_delta_pt: 80.0,
        },
    ));
    run.play(0.8);
    run.drain(120);

    assert_eq!(run.rec.frame_meta.len(), run.rec.frames);
    assert!((run.rec.scale_at(0) - 2.0).abs() < 1e-6);
    assert!(run.rec.frame_meta.windows(2).all(|w| w[1].timestamp_s > w[0].timestamp_s));

    let findings = run.finish();
    let v2_failures: Vec<_> = findings
        .iter()
        .filter(|f| {
            matches!(
                f.kind,
                "missing-effect" | "wake-after-drain" | "anchor-break" | "lost-visible-anchor"
            )
        })
        .collect();
    assert!(v2_failures.is_empty(), "clean live disclosure + 120-tick drain failed: {findings:?}");

    let json = run.rec.to_json();
    let replayed = check_json(&json).expect("round-trip live Recording JSON");
    assert_eq!(
        findings.iter().map(|f| (f.kind, f.frame, &f.element)).collect::<Vec<_>>(),
        replayed.iter().map(|f| (f.kind, f.frame, &f.element)).collect::<Vec<_>>(),
    );

    // Positive live-Runtime checks: an instant cut on a witnessed anchor flags `anchor-break`
    // despite `tx.instant()`, and a no-op action flags `missing-effect`.
    let mut bad_run = Run::new(
        Runtime::new(Disclosure::default(), view, (400.0, 300.0), Env::new(true, 2.0)),
        120.0,
    );
    bad_run.idle(0.5);
    bad_run.step();
    bad_run.watch_anchor(AnchorWitness::new("toggle", "panel/toggle"));
    bad_run.act("instant-cut", |rt| {
        rt.update(|s, tx| {
            s.open = true;
            tx.instant();
        });
    });
    let noop_frame = bad_run.rec.frames;
    bad_run.act("noop-press", |_rt| {});
    bad_run.expect_action(ActionContract::new(
        "noop-press",
        noop_frame,
        6,
        ExpectedEffect::GeometryDelta {
            selector: "panel".into(),
            min_delta_pt: 20.0,
        },
    ));
    bad_run.step_n(8);
    let bad_findings = bad_run.finish();
    assert!(
        bad_findings.iter().any(|f| f.kind == "anchor-break"),
        "witnessed live anchor must flag instant cut: {bad_findings:?}"
    );
    assert!(
        bad_findings.iter().any(|f| f.kind == "missing-effect" && f.frame == noop_frame),
        "no-op live action must flag missing-effect: {bad_findings:?}"
    );
}
#[test]
fn live_runtime_native_clear_border_xy_thumbs_keeps_glides_flights_and_zero_drain() {
    use std::cell::Cell;
    use std::rc::Rc;

    use rune::motion_gate::{
        AlphaWitness, AnchorWitness, RasterSeamSpec, ViewportWitness, check_json,
    };
    use rune::present::{
        ScrollChromeDriver, VerticalNativeBarSnapshot, VerticalNativeChromeSpec,
    };
    use rune::{Direction, Live, ScrollPos, ScrollSpec, Spring, WheelEvent, el};

    // 1. Native vertical scrollbar with `clear_border = 2.0` (matching `ScrollBarStyle::native()`)
    // plus a sibling `"scroll-bar-x"` containing a horizontal `"thumb"`, tested at 1x and 2x Retina,
    // across notched mouse wheel ease, programmatic `Tx::scroll_to` glide, `Tx::keep_on_screen`,
    // and `Run::drain(0)`.
    struct MiniNativeBar {
        pos: Cell<ScrollPos>,
        track: Live<[f32; 4]>,
        slot: Live<[f32; 4]>,
        thumb: Live<[f32; 4]>,
    }

    struct MiniNativeDriver(Rc<MiniNativeBar>);

    impl ScrollChromeDriver for MiniNativeDriver {
        fn on_normal_scroll(&self, mut at: ScrollPos, _scrolled: bool, _instant: bool, _now: f64) {
            at.viewport = at.drawn;
            self.0.pos.set(at);
            let len = (at.viewport[1] - 8.0).max(0.0);
            let shows = at.max[1] > 0.5 && len >= 32.0;
            self.0.track.snap([at.viewport[0] - 8.0, 4.0, 8.0, if shows { len } else { 0.0 }]);
            let raw_len = (len * at.viewport[1] / (at.viewport[1] + at.max[1]).max(1.0))
                .max(32.0)
                .min(len);
            let raw_top = if at.max[1] > 0.0 {
                (len - raw_len) * (at.offset[1] / at.max[1]).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let h = if shows { (raw_len - 4.0).max(0.0) } else { 0.0 };
            self.0.slot.snap([2.0, raw_top + 2.0, 4.0, h]);
            self.0.thumb.snap([0.0, 0.0, 4.0, h]);
        }

        fn snapshot_vertical_native(&self, _now: f64) -> Option<VerticalNativeBarSnapshot> {
            let at = self.0.pos.get();
            let len = at.viewport[1] - 8.0;
            let shows = at.max[1] > 0.5 && len >= 32.0;
            Some(VerticalNativeBarSnapshot {
                spec: VerticalNativeChromeSpec {
                    viewport_size: at.viewport,
                    max_scroll: at.max,
                    strip_width: 8.0,
                    thumb_width: 4.0,
                    widest_width: 4.0,
                    edge_gap: 2.0,
                    top_offset: 0.0,
                    end_offset: 0.0,
                    inset: 4.0,
                    min_thumb: 32.0,
                    clear_border: 2.0,
                    device_pixels: 0.0,
                    gutter: false,
                    centered: false,
                    thumb_only: false,
                    rtl: at.direction == Direction::Rtl,
                },
                visible: shows,
                overlay: false,
            })
        }

        fn commit_pose_scroll(
            &self,
            mut at: ScrollPos,
            slot_local_rect: [f32; 4],
            thumb_local_rect: [f32; 4],
            _overlay: bool,
            _now: f64,
        ) {
            at.viewport = at.drawn;
            self.0.pos.set(at);
            self.0.slot.store_quiet(slot_local_rect);
            self.0.thumb.store_quiet(thumb_local_rect);
        }
    }

    #[derive(Clone)]
    struct ScrollScene {
        expanded_above: bool,
        bar: Rc<MiniNativeBar>,
    }

    fn scroll_view(s: &ScrollScene, _: &mut Cx<ScrollScene>) -> El {
        let bar = s.bar.clone();
        let above_h = if s.expanded_above { 180.0 } else { 60.0 };
        let mut content = col()
            .w_full()
            .child(el().key("above").w_full().h(above_h).fill(Color::srgb(0x232833)))
            .child(
                el().key("anchor-row")
                    .w_full()
                    .h(28.0)
                    .fill(Color::srgb(0x3a6ea5))
                    .child(text("Pinned Reader Row").key("anchor-label")),
            );
        for idx in 0..16 {
            content = content.child(
                el().key(format!("tail-{idx}"))
                    .w_full()
                    .h(48.0)
                    .fill(Color::srgb(0x1b1f27)),
            );
        }
        let vp = col()
            .key("vp")
            .w_full()
            .h(220.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .bind_path(move |_, patch| {
                patch.native_scroll_chrome(Rc::new(MiniNativeDriver(bar.clone())));
            })
            .child(content);
        let slot = el()
            .key("thumb-slot")
            .absolute(0.0, 0.0)
            .live_rect(s.bar.slot.smooth(Spring::NONE))
            .child(
                el().key("thumb")
                    .absolute(0.0, 0.0)
                    .live_rect(s.bar.thumb.smooth(Spring::NONE))
                    .fill(Color::WHITE),
            );
        let v_track = el()
            .key("scroll-bar")
            .absolute(0.0, 0.0)
            .live_rect(&s.bar.track)
            .a11y_hidden()
            .child(slot);
        // Decoy horizontal scrollbar with its own `"thumb"` at y=208, h=6 (would fail vertical
        // `thumb-phase` by >100 px if `paint_probe` ever probed `"scroll-bar-x"`'s thumb!).
        let h_track = el()
            .key("scroll-bar-x")
            .absolute(4.0, 208.0)
            .size(300.0, 8.0)
            .a11y_hidden()
            .child(
                el().key("thumb-slot")
                    .absolute(20.0, 2.0)
                    .size(40.0, 4.0)
                    .child(el().key("thumb").size(40.0, 4.0).fill(Color::WHITE)),
            );
        let area = el().key("scroll-area").w_full().h(220.0).child(vp).child(v_track).child(h_track);
        col()
            .w_full()
            .h_full()
            .child(el().key("toolbar").w_full().h(32.0).child(text("Header").key("title")))
            .child(area)
    }

    for scale in [1.0_f32, 2.0] {
        let state = ScrollScene {
            expanded_above: false,
            bar: Rc::new(MiniNativeBar {
                pos: Cell::new(ScrollPos::default()),
                track: Live::new([0.0; 4]),
                slot: Live::new([0.0; 4]),
                thumb: Live::new([0.0; 4]),
            }),
        };
        let rt = Runtime::new(state, scroll_view, (360.0, 260.0), Env::new(true, scale));
        let mut run = Run::new(rt, 120.0);
        run.idle(0.25);
        run.step();
        run.watch_viewport(ViewportWitness::new("vp"))
            .watch_anchor(AnchorWitness::new("toolbar-title", "toolbar/title"))
            .watch_anchor(AnchorWitness::new("reader-row", "anchor-row").in_viewport("vp"));

        // Notched mouse wheel ease across multiple frames.
        run.act("wheel-down", |rt| {
            rt.wheel_event(WheelEvent::new(0.0, -40.0).notch(true).at(120.0, 120.0));
        });
        run.step_n(24);

        // Programmatic `Tx::scroll_to` spring glide keeping `anchor-row` (y=60..88) visible on screen.
        run.act("programmatic-glide", |rt| {
            rt.update(|_, tx| tx.scroll_to("vp", 0.0, 45.0));
        });
        run.play(0.45);

        // Spring expansion above `anchor-row` compensated every frame by `Tx::keep_on_screen`
        // (records real per-frame `committed_keep_y` steps summing to +120.0 pt across the spring).
        let keep_frame = run.rec.frames;
        run.act("expand-above-with-keep", |rt| {
            rt.update(|st, tx| {
                st.expanded_above = true;
                tx.keep_on_screen("anchor-row");
            });
        });
        run.play(0.55);
        run.drain(0);

        let keep_sample = &run.rec.scroll_tracks[keep_frame][0];
        let total_keep: f32 = run.rec.scroll_tracks[keep_frame..]
            .iter()
            .map(|list| list[0].committed_keep_y)
            .sum();
        assert!(
            keep_sample.committed_keep_y > 0.5 && (total_keep - 120.0).abs() < 1.0,
            "scale={scale}: expected real per-frame committed_keep_y summing to +120 pt, got first={} total={total_keep}",
            keep_sample.committed_keep_y
        );
        assert_eq!(keep_sample.thumb_spec, Some((32.0, 0.0, 2.0)));

        let findings = run.finish();
        let bad: Vec<_> = findings
            .iter()
            .filter(|f| {
                matches!(
                    f.kind,
                    "thumb-phase" | "viewport-phase" | "anchor-break" | "lost-visible-anchor" | "wake-after-drain"
                )
            })
            .collect();
        assert!(bad.is_empty(), "scale={scale}: unexpected v2 findings: {bad:?}");

        let json = run.rec.to_json();
        let replayed = check_json(&json).expect("round-trip native scroll chrome JSON");
        assert_eq!(
            findings.iter().map(|f| (f.kind, f.frame, &f.element)).collect::<Vec<_>>(),
            replayed.iter().map(|f| (f.kind, f.frame, &f.element)).collect::<Vec<_>>(),
        );
    }

    // 2. Active `Tx::fly_text` text flight into a clipped destination reports lifted flight clip
    // and target alpha in `motion_probes`, and `Run::pixels` `luma_frames` round-trip through JSON.
    #[derive(Default)]
    struct FlightApp {
        sent: bool,
    }

    fn flight_view(s: &FlightApp, _: &mut Cx<FlightApp>) -> El {
        let mut timeline = col().key("timeline").w_full().h(80.0).clip_y();
        if s.sent {
            timeline = timeline.child(
                el().key("dest-wrap")
                    .opacity(0.4)
                    .child(text("Hello flight").key("dest-msg")),
            );
        }
        let composer = col().key("composer").mt(120.0).child(
            if s.sent {
                el().size(120.0, 24.0)
            } else {
                text("Hello flight").key("draft-msg")
            },
        );
        col().w_full().h_full().child(timeline).child(composer)
    }

    let rt = Runtime::new(FlightApp::default(), flight_view, (320.0, 220.0), Env::new(true, 2.0));
    let mut flight_run = Run::new(rt, 120.0);
    flight_run.pixels(|_rt| Some((16, 16, vec![64u8; 16 * 16 * 4])));
    flight_run.idle(0.1);
    flight_run.step();
    flight_run
        .watch_alpha(AlphaWitness::new("dest-msg"))
        .watch_raster_seam(RasterSeamSpec::new("timeline"));
    let launch_k = flight_run.rec.frames;
    flight_run.act("send-flight", |rt| {
        rt.update(|s, tx| {
            s.sent = true;
            tx.fly_text("draft-msg", "dest-msg");
        });
    });
    flight_run.step_n(12);
    let dest_track = flight_run
        .rec
        .tracks
        .iter()
        .find(|t| t.path.ends_with("dest-msg"))
        .expect("dest-msg track");
    let (_, flying_snap) = dest_track
        .frames
        .iter()
        .find(|(k, _)| *k == launch_k + 1)
        .expect("flying frame snap");
    // While airborne from y>=120 toward the 80pt-tall clipped timeline, lifted flight clip follows the
    // airborne box below y=80 (keeping `vis` non-empty instead of clipping to 0..80) and `eff_op` uses
    // `f.target_alpha` (not multiplied by `dest-wrap`'s 0.4 opacity).
    assert!(
        flying_snap.clip[1] + flying_snap.clip[3] > 85.0 && flying_snap.vis[3] > 10.0,
        "flying text must report lifted flight clip rather than 80pt destination clip: clip={:?} vis={:?}",
        flying_snap.clip,
        flying_snap.vis
    );
    assert!(
        (flying_snap.eff_op - flying_snap.op).abs() < 1e-5,
        "flying text eff_op must equal flight target_alpha (unmultiplied by 0.4 wrapper): eff_op={} op={}",
        flying_snap.eff_op,
        flying_snap.op
    );
    let peak_airborne_eff = dest_track
        .frames
        .iter()
        .filter(|(k, _)| *k > launch_k && *k <= launch_k + 12)
        .map(|(_, s)| s.eff_op)
        .fold(0.0_f32, f32::max);
    assert!(
        peak_airborne_eff > 0.45,
        "airborne flight target_alpha must exceed 0.4 destination wrapper opacity: {peak_airborne_eff}"
    );
    assert_eq!(flight_run.rec.luma_frames.len(), flight_run.rec.frames);
    let live_f = flight_run.finish();
    let json_f = check_json(&flight_run.rec.to_json()).expect("flight + luma JSON replay");
    assert_eq!(
        live_f.iter().map(|f| (f.kind, f.frame, &f.element)).collect::<Vec<_>>(),
        json_f.iter().map(|f| (f.kind, f.frame, &f.element)).collect::<Vec<_>>(),
    );
}
