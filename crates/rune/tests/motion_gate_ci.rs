//! Fast PR CI integration tests for `rune::motion_gate` rules (`scroll-fight`, strict `0.25 px`
//! `pixel-jitter`, `pinned-tail-jitter`, and scale-aware `fold-header-overlap`). Runs in a
//! lightweight integration test target so `motion-check` stays well inside `ubuntu-latest` RAM.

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