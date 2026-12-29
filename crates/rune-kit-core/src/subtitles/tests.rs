//! Unit and headless `Runtime` tests for [`SubtitleOverlay`].

use rune::{
    Color, Cx, El, Env, Runtime, SubtitleAlign, SubtitleBorderStyle, SubtitleCue, SubtitleFade,
    SubtitleMargins, SubtitlePosition, SubtitleRun, SubtitleStyle, el,
};

use super::resolve::{
    HAlign, VAlign, anchor_box_origin, resolve_cue, resolve_margins, resolve_scale,
    sort_cue_indices,
};
use super::{SubtitleOverlay, SubtitleOverlayStyle};
use crate::Kit;

const WHITE: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
const BLACK: Color = Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 };

fn make_run(text: &str, style: SubtitleStyle, karaoke_ms: Option<u32>) -> SubtitleRun {
    let mut r = SubtitleRun::default();
    r.text = text.to_owned();
    r.style = style;
    r.karaoke_ms = karaoke_ms;
    r
}

fn make_ass_cue(text: &str, start: f64, end: f64) -> SubtitleCue {
    let mut style = SubtitleStyle::default();
    style.font_size = Some(40.0);
    style.primary_color = WHITE;
    style.secondary_color = RED;
    style.outline_color = BLACK;
    style.back_color = BLUE;
    style.outline = 2.0;
    style.shadow = 3.0;

    let mut cue = SubtitleCue::default();
    cue.start = start;
    cue.end = end;
    cue.play_res = Some((1920, 1080));
    cue.margins = SubtitleMargins { left: 100, right: 100, vertical: 60 };
    cue.alignment = SubtitleAlign::BottomCenter;
    cue.style = style.clone();
    cue.text = text.to_owned();
    cue.runs = vec![make_run(text, style, None)];
    cue
}

#[test]
fn sorts_cues_by_layer_start_and_order() {
    let mut c0 = make_ass_cue("top", 0.0, 5.0);
    c0.layer = 2;
    c0.order = 0;
    let mut c1 = make_ass_cue("late", 2.0, 5.0);
    c1.layer = 0;
    c1.order = 0;
    let mut c2 = make_ass_cue("early-b", 1.0, 5.0);
    c2.layer = 0;
    c2.order = 2;
    let mut c3 = make_ass_cue("early-a", 1.0, 5.0);
    c3.layer = 0;
    c3.order = 1;

    let order = sort_cue_indices(&[c0, c1, c2, c3]);
    assert_eq!(order, vec![3, 2, 1, 0]);
}

#[test]
fn play_res_scaling_and_margins_follow_ass_axes() {
    let scale = resolve_scale(Some((1920, 1080)), None, [960.0, 540.0]);
    assert!(scale.has_play_res);
    assert!((scale.sx - 0.5).abs() < 1e-5);
    assert!((scale.sy - 0.5).abs() < 1e-5);
    assert!((scale.unit - 0.5).abs() < 1e-5);

    let m = resolve_margins(SubtitleMargins { left: 100, right: 200, vertical: 60 }, scale, [960.0, 540.0], 1.0);
    assert!((m.left - 50.0).abs() < 1e-5);
    assert!((m.right - 100.0).abs() < 1e-5);
    assert!((m.vertical - 30.0).abs() < 1e-5);

    // Oversized margins clamp proportionally instead of inverting available width.
    let big = resolve_margins(SubtitleMargins { left: 1500, right: 1500, vertical: 2000 }, scale, [960.0, 540.0], 1.0);
    assert!(big.left + big.right <= 959.0 + 1e-3);
    assert!(big.vertical <= 539.0 + 1e-3);

    // Anchor box origin places the chosen corner/edge/center at (ax, ay).
    assert_eq!(anchor_box_origin(100.0, 200.0, [400.0, 300.0], HAlign::Left, VAlign::Top), (100.0, 200.0));
    assert_eq!(anchor_box_origin(100.0, 200.0, [400.0, 300.0], HAlign::Center, VAlign::Bottom), (-100.0, -100.0));
    assert_eq!(anchor_box_origin(100.0, 200.0, [400.0, 300.0], HAlign::Right, VAlign::Middle), (-300.0, 50.0));
}

#[test]
fn move_and_fade_interpolate_at_passed_time() {
    let mut cue = make_ass_cue("Moving", 10.0, 14.0);
    cue.position = Some(SubtitlePosition::Move {
        x1: 0.0,
        y1: 100.0,
        x2: 1920.0,
        y2: 500.0,
        start_ms: Some(1000.0),
        end_ms: Some(3000.0),
    });
    cue.fade = Some(SubtitleFade { in_ms: 1000, out_ms: 1000 });
    let cfg = SubtitleOverlayStyle::default();

    // At exact cue start with 1000 ms fade-in, alpha is 0 and the cue is skipped.
    assert!(resolve_cue(&cue, 10.0, [960.0, 540.0], &cfg).is_none());

    // Halfway through fade-in (10.5 s), before move starts (11.0 s).
    let early = resolve_cue(&cue, 10.5, [960.0, 540.0], &cfg).expect("visible at 10.5s");
    assert!((early.alpha - 0.5).abs() < 1e-4);
    assert_eq!(early.anchor, Some((0.0, 50.0)));

    // Midpoint of move (12.0 s), fully opaque.
    let mid = resolve_cue(&cue, 12.0, [960.0, 540.0], &cfg).expect("visible at 12.0s");
    assert!((mid.alpha - 1.0).abs() < 1e-4);
    let (ax, ay) = mid.anchor.expect("anchored");
    assert!((ax - 480.0).abs() < 1e-3);
    assert!((ay - 150.0).abs() < 1e-3);

    // Halfway through fade-out (13.5 s), after move ends (13.0 s).
    let late = resolve_cue(&cue, 13.5, [960.0, 540.0], &cfg).expect("visible at 13.5s");
    assert!((late.alpha - 0.5).abs() < 1e-4);
    assert_eq!(late.anchor, Some((960.0, 250.0)));
}

#[test]
fn karaoke_steps_syllables_from_secondary_to_primary() {
    let mut cue = make_ass_cue("Hel lo", 1.0, 5.0);
    let st = cue.style.clone();
    cue.runs = vec![
        make_run("", st.clone(), Some(200)), // leading 200 ms delay
        make_run("Hel", st.clone(), Some(500)),
        make_run("lo", st, Some(400)),
    ];
    let cfg = SubtitleOverlayStyle::default();

    // At 1.1 s (100 ms elapsed): both syllables still waiting -> secondary (RED).
    let r0 = resolve_cue(&cue, 1.1, [960.0, 540.0], &cfg).expect("cue");
    assert_eq!(r0.content, "Hello");
    assert_eq!(r0.spans.len(), 2);
    assert_eq!(r0.spans[0].color, Some(RED));
    assert_eq!(r0.spans[1].color, Some(RED));

    // At 1.3 s (300 ms elapsed): "Hel" is active (base WHITE), "lo" is still RED.
    let r1 = resolve_cue(&cue, 1.3, [960.0, 540.0], &cfg).expect("cue");
    assert_eq!(r1.spans.len(), 1);
    assert_eq!((r1.spans[0].start, r1.spans[0].end), (3, 5));
    assert_eq!(r1.spans[0].color, Some(RED));

    // At 1.8 s (800 ms elapsed): both active (base WHITE, no color override spans).
    let r2 = resolve_cue(&cue, 1.8, [960.0, 540.0], &cfg).expect("cue");
    assert!(r2.spans.is_empty());
}

#[test]
fn per_run_stroke_shadow_italic_reset_and_opaque_box() {
    let mut cue = make_ass_cue("AB", 0.0, 4.0);
    let mut s1 = cue.style.clone();
    s1.italic = true;
    s1.underline = true;
    s1.outline = 4.0;
    s1.outline_color = RED;
    s1.shadow = 6.0;
    s1.blur = 2.0;
    let mut s2 = cue.style.clone();
    s2.italic = false; // `\i0` override
    s2.strikeout = true;
    s2.outline = 0.0; // `\bord0` override
    s2.shadow = 2.0;
    s2.back_color = GREEN;
    cue.runs = vec![make_run("A", s1, None), make_run("B", s2, None)];

    let cfg = SubtitleOverlayStyle::default();
    let rc = resolve_cue(&cue, 1.0, [960.0, 540.0], &cfg).expect("cue");
    assert!(!rc.base_italic, "mixed italic runs must leave base non-italic so \\i0 works");
    assert!(rc.spans.iter().any(|sp| sp.start == 0 && sp.end == 1 && sp.italic && sp.underline == Some(WHITE)));
    assert_eq!(rc.strikes, vec![(1, 2, Some(WHITE))]);
    assert!(rc.uniform_stroke.is_none());
    assert_eq!(rc.stroke_ranges.len(), 1);
    assert_eq!(rc.stroke_ranges[0].0, 0..1);
    assert!((rc.stroke_ranges[0].1.width - 2.0).abs() < 1e-4);
    assert_eq!(rc.stroke_ranges[0].1.color, RED);
    assert!(rc.uniform_shadow.is_none());
    assert_eq!(rc.shadow_ranges.len(), 2);
    // `\blur2` at 0.5x scale => sigma 1.0 => CSS blur radius 2.0.
    assert!((rc.shadow_ranges[0].1.blur - 2.0).abs() < 1e-4);
    assert_eq!(rc.shadow_ranges[1].1.color, GREEN);

    // Uniform effects collapse to the single-pass element-level fields.
    let uniform = resolve_cue(&make_ass_cue("Hi", 0.0, 2.0), 0.5, [960.0, 540.0], &cfg).expect("cue");
    assert!(uniform.uniform_stroke.is_some() && uniform.stroke_ranges.is_empty());
    assert!(uniform.uniform_shadow.is_some() && uniform.shadow_ranges.is_empty());

    // OpaqueBox suppresses glyph stroke/shadow and emits a box backdrop.
    let mut boxed = make_ass_cue("Box", 0.0, 2.0);
    boxed.style.border_style = SubtitleBorderStyle::OpaqueBox;
    boxed.runs[0].style.border_style = SubtitleBorderStyle::OpaqueBox;
    let brc = resolve_cue(&boxed, 0.5, [960.0, 540.0], &cfg).expect("boxed");
    assert!(brc.uniform_stroke.is_none() && brc.uniform_shadow.is_none());
    let bd = brc.backdrop.expect("opaque box backdrop");
    assert_eq!(bd.color, BLACK);
    assert!(bd.shadow.is_some());

    // Plain WebVTT cue (`play_res: None`, no outline/shadow) gets the default translucent backdrop.
    let mut vtt = SubtitleCue::default();
    vtt.text = "Caption".to_owned();
    let vrc = resolve_cue(&vtt, 0.0, [640.0, 360.0], &cfg).expect("vtt");
    assert!(vrc.backdrop.is_some());
    let vrc_no_bg = resolve_cue(&vtt, 0.0, [640.0, 360.0], &cfg.plain_background(None)).expect("vtt");
    assert!(vrc_no_bg.backdrop.is_none());
}

#[test]
fn headless_runtime_renders_overlay_without_requesting_extra_frames() {
    struct App {
        cues: Vec<SubtitleCue>,
        time: f64,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        el()
            .size(640.0, 360.0)
            .child(SubtitleOverlay::new(&s.cues, s.time, [640.0, 360.0]).key("subs").build(&k))
    }

    let mut top = make_ass_cue("Top", 0.0, 5.0);
    top.alignment = SubtitleAlign::TopCenter;
    top.layer = 1;
    let mut pos = make_ass_cue("Sign", 0.0, 5.0);
    pos.position = Some(SubtitlePosition::Static { x: 960.0, y: 540.0 });
    pos.alignment = SubtitleAlign::MiddleCenter;
    pos.runs[0].style.angle = 15.0;
    let mut multi = make_ass_cue("AB", 0.0, 5.0);
    let mut s2 = multi.style.clone();
    s2.outline_color = RED;
    s2.outline = 6.0;
    multi.runs = vec![make_run("A", multi.style.clone(), None), make_run("B", s2, None)];

    let mut rt = Runtime::new(
        App { cues: vec![top, pos, multi], time: 1.0 },
        view,
        (640.0, 360.0),
        Env::new(true, 1.0),
    );
    let want_next = rt.frame(0.0);
    assert!(!want_next, "SubtitleOverlay must not schedule its own animation frames");
    let elems = rt.elements();
    let root = elems.iter().find(|e| e.key.as_deref() == Some("subs")).expect("overlay root");
    assert_eq!(root.rect, [0.0, 0.0, 640.0, 360.0]);
    let idx_ab = elems.iter().position(|e| e.text.as_deref() == Some("AB")).expect("AB cue");
    let idx_sign = elems.iter().position(|e| e.text.as_deref() == Some("Sign")).expect("Sign cue");
    let idx_top = elems.iter().position(|e| e.text.as_deref() == Some("Top")).expect("Top cue");
    assert!(idx_ab < idx_top && idx_sign < idx_top, "layer 1 cue must emit after layer 0 cues");
    let sign_r = elems[idx_sign].rect;
    let sign_cx = sign_r[0] + sign_r[2] * 0.5;
    let sign_cy = sign_r[1] + sign_r[3] * 0.5;
    assert!((sign_cx - 320.0).abs() < 2.0 && (sign_cy - 180.0).abs() < 2.0, "expected centered Sign, got {sign_r:?}");
    assert!(elems[idx_top].rect[1] < 80.0, "TopCenter cue should sit near top: {:?}", elems[idx_top].rect);
    assert!(elems[idx_ab].rect[1] > 260.0, "BottomCenter cue should sit near bottom: {:?}", elems[idx_ab].rect);

    // Advancing playback time lands immediately with no follow-up spring frame.
    rt.update(|s, _| s.time = 2.0);
    assert!(!rt.frame(1.0), "time updates must stay idle-free");
}
