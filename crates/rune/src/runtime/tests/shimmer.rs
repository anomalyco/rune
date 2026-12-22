#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use super::*;
use crate::{Color, TextStyle, text};

/// A text shimmer: a clipped window slides across a dim label while the bright copy inside it
/// slides back by the same amount, so the copy stays on the label. Both loops wait out the
/// same delay, which the view works out afresh from the clock each time it builds.
#[derive(Clone, Copy)]
struct Shimmer {
    since: f64,
    now: f64,
    snap: bool,
    zoom: f32,
    on: bool,
    tail: bool,
    pad: f32,
    ring: bool,
    band: f32,
    /// When the bright copy mounts (app clock); the window mounts with `on`.
    lit_at: f64,
}

const DIM: Color = Color { r: 0.3, g: 0.3, b: 0.3, a: 1.0 };
const LIT: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
const LABEL_W: f32 = 52.0;
const SPEED: f32 = 90.0;

fn base() -> Shimmer {
    Shimmer { since: 0.0, now: 0.0, snap: true, zoom: 1.0, on: true, tail: false, pad: 0.0, ring: false, band: 30.0, lit_at: f64::NEG_INFINITY }
}

fn period(s: &Shimmer) -> f64 { f64::from((LABEL_W + s.band) / SPEED) }

fn shimmer_view(s: &Shimmer, _: &mut Cx<Shimmer>) -> El {
    let font = TextStyle::new(13.0, 400.0);
    let w = s.band;
    let (x0, x1) = (-w, LABEL_W);
    let p = period(s);
    let delay = { let d = (-(s.now - s.since) / p).rem_euclid(1.0) * p; if d > p - 1e-6 { 0.0 } else { d } };
    let spec = |a: f32, b: f32| rune_motion::LoopSpec { delay, ..rune_motion::LoopSpec::slide(p, [a, 0.0], [b, 0.0]).easing(rune_motion::Easing::LINEAR) };
    let lit = el().key("lit").absolute(0.0, 0.0).w(w).h_full().looping(spec(-x0 / w, -x1 / w))
        .child(text("Working").font(font).color(LIT).absolute(0.0, 0.0));
    let sheen = el().key("sheen").absolute(0.0, 0.0).w(w).h_full().clip_fade(w / 2.0, 0.0, w / 2.0, 0.0)
        .looping(spec(x0 / w, x1 / w)).children((s.now >= s.lit_at).then_some(lit)).pixel_snap(s.snap);
    let label = crate::row().child(text("Working").key("label").font(font).color(DIM)).children(s.on.then_some(sheen));
    let mut ring = el().key("ring").size(14.0, 14.0);
    if s.ring {
        for k in 0..3 {
            ring = ring.child(el().key(format!("d{k}")).absolute(k as f32 * 5.0, 5.0).size(3.0, 3.0).fill(DIM)
                .cycle(crate::Cycle { period: 1.2, phase: k as f32 / 3.0, stops: &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)], still: 0.2, fps: 30.0 }));
        }
    }
    let row = crate::row().key("working").h(28.0).gap(8.0).center_y().pb(12.0).child(ring).child(label);
    let row = if s.tail { el().w_full().h(28.0).motion(rune_motion::Spring::new(0.3, 0.0)).child(row.absolute(0.0, 0.0).opacity(1.0)) } else { row };
    let content = col().size(400.0, 60.0).pl(s.pad).pt(s.pad / 2.0).child(row);
    // The whole UI zoomed, as an app's zoom setting does it.
    el().size(400.0, 60.0).center().child(el().size(400.0 / s.zoom, 60.0 / s.zoom).scale(s.zoom).child(content))
}

/// For each bright glyph quad, how far (device px) its centre sits from the dim glyph it
/// copies. A glyph drawn between pixels takes a slightly larger quad, and one sampled from its
/// rest-size raster under a zoom that is still settling a larger one again, so sizes match
/// loosely.
fn lit_offsets(rt: &Runtime<Shimmer>) -> Vec<f32> {
    let srgb = rt.srgb_blend();
    let glyphs = |c: Color| {
        let want = if srgb { c.premul_srgb(1.0) } else { c.premul(1.0) };
        rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph) && (i.fill[0] - want[0]).abs() < 0.02 && (i.fill[1] - want[1]).abs() < 0.02)
            .map(|i| i.rect).collect::<Vec<_>>()
    };
    let (dim, lit) = (glyphs(DIM), glyphs(LIT));
    lit.iter().map(|l| {
        dim.iter().filter(|d| (d[2] - l[2]).abs() < 3.0 && (d[3] - l[3]).abs() < 3.0)
            .map(|d| (l[0] + l[2] / 2.0) - (d[0] + d[2] / 2.0)).min_by(|a, b| a.abs().total_cmp(&b.abs())).unwrap_or(f32::NAN)
    }).collect()
}

/// A shimmer at 2× in the default font smoothing.
fn shimmer_rt(s: Shimmer) -> Runtime<Shimmer> {
    Runtime::new(s, shimmer_view, (400.0, 60.0), Env::new(true, 2.0))
}

/// Pixel snapping moves a glyph by up to one device px. Above 33 ppem (13 pt zoomed 1.6×)
/// CoreGraphics' pens go to whole pixels, so a copy whose origin is a fraction off can land one
/// more pixel away, as CoreText's would. More is a misplaced copy: these tests check motion,
/// not placement.
const GLYPH_PX: f32 = 2.0;

fn worst_of(rt: &Runtime<Shimmer>, worst: f32) -> f32 {
    let w = lit_offsets(rt).into_iter().fold(0.0f32, |a, b| if b.is_nan() || b.abs() > a.abs() { b } else { a });
    if w.is_nan() || w.abs() > worst.abs() { w } else { worst }
}

fn run(rt: &mut Runtime<Shimmer>, frames: usize) -> f32 {
    let mut worst = 0.0f32;
    let dt = 1.0 / 120.0;
    for _ in 0..frames {
        rt.state.now += dt;
        rt.invalidate();
        rt.frame(dt);
        worst = worst_of(rt, worst);
    }
    worst
}

fn worst_offset(snap: bool, zoom: f32, mount_at: f64) -> f32 {
    let s = Shimmer { now: mount_at, snap, zoom, ..base() };
    let mut rt = shimmer_rt(s);
    rt.frame(0.0);
    run(&mut rt, (period(&s) * 2.5 * 120.0) as usize)
}

#[test]
fn a_counter_sliding_shimmer_keeps_its_bright_copy_on_the_label() {
    let mut bad = Vec::new();
    for zoom in [1.0, 1.1, 0.9, 1.25] {
        for snap in [true, false] {
            for mount_at in [0.0, 0.5] {
                let w = worst_offset(snap, zoom, mount_at);
                // An opted-out shimmer over a snapped label rounds its glyphs on its own, up to
                // a whole pixel from the label's.
                let bound = if snap { GLYPH_PX } else { GLYPH_PX + 1.0 / 64.0 };
                if w.abs().is_nan() || w.abs() >= bound { bad.push((zoom, snap, mount_at, w)); }
            }
        }
    }
    assert!(bad.is_empty(), "the bright copy drifts off the label (zoom, snap, mounted at, px): {bad:?}");
}

#[test]
fn a_shimmer_that_stops_and_starts_again_keeps_its_bright_copy_on_the_label() {
    let mut bad = Vec::new();
    for tail in [false, true] {
        for off_frames in [1usize, 6, 60] {
            for stop_at in [0.3f64, 0.9, 1.5] {
                let s = Shimmer { tail, ..base() };
                let mut rt = shimmer_rt(s);
                rt.frame(0.0);
                run(&mut rt, (stop_at * 120.0) as usize);
                rt.state.on = false;
                run(&mut rt, off_frames);
                rt.state.on = true;
                rt.state.since = rt.state.now;
                let w = run(&mut rt, (period(&s) * 2.5 * 120.0) as usize);
                if w.abs().is_nan() || w.abs() >= GLYPH_PX { bad.push((tail, off_frames, stop_at, w)); }
            }
        }
    }
    assert!(bad.is_empty(), "the bright copy drifts off the label after a restart (tail, frames off, stopped at, px): {bad:?}");
}

fn loop_offsets(rt: &Runtime<Shimmer>) -> Option<(f32, f32)> {
    let find = |key: &str| rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.path.ends_with(key)).map(|n| n.id);
    let (s, l) = (find("/sheen")?, find("/lit")?);
    let off = |id| rt.scene.get(id, prop::OFFSET).map_or(0.0, |v| v.x);
    Some((off(s), off(l)))
}

#[test]
fn a_shimmer_stopped_while_waiting_restarts_in_step() {
    let mut bad = Vec::new();
    for stop_at in [0.2f64, 0.7, 1.2] {
        for gap in [0.05f64, 0.5] {
            // Mounted 0.8 s into a 2.13 s pass: both loops wait 1.33 s for the next.
            let s = Shimmer { since: -0.8, band: 140.0, ..base() };
            let mut rt = shimmer_rt(s);
            rt.frame(0.0);
            run(&mut rt, (stop_at * 120.0) as usize);
            rt.state.on = false;
            run(&mut rt, (gap * 120.0) as usize);
            rt.state.on = true;
            rt.state.since = rt.state.now;
            let mut worst = 0.0f32;
            for _ in 0..(period(&s) * 1.5 * 120.0) as usize {
                rt.state.now += 1.0 / 120.0;
                rt.invalidate();
                rt.frame(1.0 / 120.0);
                if let Some((a, b)) = loop_offsets(&rt) {
                    let d = a + b;
                    if d.abs() > worst.abs() { worst = d; }
                }
            }
            if worst.abs() > 0.01 { bad.push((stop_at, gap, worst)); }
        }
    }
    assert!(bad.is_empty(), "the bright copy's slide falls out of step with its window (stopped at, gap, pt): {bad:?}");
}

#[test]
fn a_shimmer_under_a_hovering_pointer_and_late_frames_stays_in_step() {
    let mut bad = Vec::new();
    for seed in 0..6u64 {
        let s = Shimmer { since: -0.8, band: 140.0, ring: true, tail: true, zoom: 1.6, pad: 40.0, ..base() };
        let mut rt = shimmer_rt(s);
        rt.frame(0.0);
        let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut rnd = move || { x ^= x << 13; x ^= x >> 7; x ^= x << 17; (x % 1000) as f64 / 1000.0 };
        let (mut worst, mut glyph) = (0.0f32, 0.0f32);
        for k in 0..900 {
            let r = rnd();
            let (catch_up, dt) = if r < 0.05 { (0.15 + rnd() * 0.3, 1.0 / 120.0) } else if r < 0.15 { (1.0 / 60.0, 1.0 / 120.0) } else { (0.0, 1.0 / 120.0) };
            rt.state.now = rt.clock + catch_up + dt;
            if rnd() < 0.2 { rt.invalidate(); }
            if rnd() < 0.3 { rt.pointer_move(150.0 + rnd() as f32 * 120.0, 20.0 + rnd() as f32 * 20.0); }
            if k == 300 { rt.state.on = false; rt.invalidate(); }
            if k == 300 + (seed as usize % 3) * 4 + 1 { rt.state.on = true; rt.state.since = rt.state.now - 0.3; rt.invalidate(); }
            rt.frame_split(catch_up, dt);
            if let Some((a, b)) = loop_offsets(&rt) && (a + b).abs() > worst.abs() { worst = a + b; }
            glyph = worst_of(&rt, glyph);
        }
        if worst.abs() > 0.01 || glyph.abs().is_nan() || glyph.abs() >= GLYPH_PX { bad.push((seed, worst, glyph)); }
    }
    assert!(bad.is_empty(), "out of step (seed, loop sum pt, glyph px): {bad:?}");
}

#[derive(Clone, Copy, Debug)]
enum Ev {
    /// No frame for this long, then one late frame, as `FrameClock` steps it.
    Stall(f64),
    /// Covered for this long: hidden wakes only, then uncovered (settles, as the window does).
    Covered(f64),
    /// Covered for this long, stopping at once and starting again halfway through.
    RestartCovered(f64),
    Stop,
    Start,
}

/// Steps `rt` like the window host for `secs` of 120 Hz frames, applying each due event and
/// recording the worst loop sum (pt) and, away from events, the worst glyph offset (px).
fn window(rt: &mut Runtime<Shimmer>, secs: f64, events: &mut Vec<(f64, Ev)>, worst: &mut (f32, f32)) {
    let start = rt.clock;
    let mut quiet_from = start + 0.6;
    while rt.clock < start + secs {
        let mut covered = false;
        let gap = match events.first().filter(|e| rt.clock - start >= e.0).map(|e| e.1) {
            None => 1.0 / 120.0,
            Some(ev) => {
                events.remove(0);
                quiet_from = quiet_from.max(rt.clock + 1.5);
                match ev {
                    Ev::Stall(g) => g,
                    Ev::Stop => { rt.state.on = false; 1.0 / 120.0 }
                    Ev::Start => { rt.state.on = true; rt.state.since = rt.clock; 1.0 / 120.0 }
                    Ev::Covered(g) | Ev::RestartCovered(g) => {
                        rt.set_live_visible(false);
                        let end = rt.clock + g;
                        let restart = matches!(ev, Ev::RestartCovered(_));
                        if restart { rt.state.on = false; }
                        while rt.clock < end {
                            rt.clock += 0.05;
                            rt.state.now = rt.clock;
                            if restart && !rt.state.on && rt.clock >= end - g / 2.0 { rt.state.on = true; rt.state.since = rt.clock; }
                            rt.invalidate();
                            rt.hidden_wake();
                        }
                        rt.set_live_visible(true);
                        rt.settle_all();
                        covered = true;
                        g
                    }
                }
            }
        };
        let step = crate::frame::clock::split(gap, rt.animating);
        if !covered { rt.clock += (gap - step.total()).max(0.0); }
        rt.state.now = rt.clock + step.total();
        rt.invalidate();
        rt.frame_split(step.catch_up, step.dt);
        // A copy mounted mid-pass waits at its start for the next pass, while the window runs.
        let waiting = |key: &str| rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.path.ends_with(key)).and_then(|n| rt.motion.loop_track(n.id))
            .is_some_and(|l| l.pending_start(rt.t).is_some());
        if waiting("/sheen") != waiting("/lit") { continue; }
        if let Some((a, b)) = loop_offsets(rt) && (a + b).abs() > worst.0.abs() { worst.0 = a + b; }
        if rt.clock >= quiet_from && rt.state.on { worst.1 = worst_of(rt, worst.1); }
    }
}

#[allow(clippy::type_complexity)]
fn assert_window_shimmer_cases(cases: Vec<(String, Shimmer, Vec<(f64, Ev)>)>) {
    let mut bad = Vec::new();
    for (tag, s, mut events) in cases {
        let mut rt = shimmer_rt(s);
        rt.frame(0.0);
        let mut worst = (0.0f32, 0.0f32);
        window(&mut rt, 7.0, &mut events, &mut worst);
        if worst.0.abs() > 0.01 || worst.1.abs().is_nan() || worst.1.abs() >= GLYPH_PX { bad.push((tag, worst)); }
    }
    assert!(bad.is_empty(), "out of step (case, (loop sum pt, glyph px)): {bad:?}");
}

#[test]
fn a_shimmer_through_what_a_real_window_does_stays_in_step() {
    let s = Shimmer { since: -0.8, band: 140.0, ring: true, tail: true, zoom: 1.6, pad: 40.0, ..base() };
    #[allow(clippy::type_complexity)]
    let cases: Vec<(String, Shimmer, Vec<(f64, Ev)>)> = vec![
        ("lit_at=0.3".into(), Shimmer { lit_at: 0.3, ..s }, vec![]),
        ("lit_at=2.9 covered".into(), Shimmer { lit_at: 2.9, ..s }, vec![(2.7, Ev::Covered(0.5))]),
        ("stall at=0.5 g=0.2".into(), s, vec![(0.5, Ev::Stall(0.2))]),
        ("stall at=1.7 g=3.0".into(), s, vec![(1.7, Ev::Stall(3.0))]),
        ("covered at=0.5 g=0.3".into(), s, vec![(0.5, Ev::Covered(0.3))]),
        ("covered at=2.0 g=6.0".into(), s, vec![(2.0, Ev::Covered(6.0))]),
        ("restart covered at=0.5 g=2.0".into(), s, vec![(0.5, Ev::RestartCovered(2.0))]),
        ("restart covered at=1.7 g=6.0".into(), s, vec![(1.7, Ev::RestartCovered(6.0))]),
        ("restart at=0.5 off=0.02 stall".into(), s, vec![(0.5, Ev::Stop), (0.52, Ev::Start), (0.62, Ev::Stall(0.4))]),
        ("restart at=2.0 off=0.2 stall".into(), s, vec![(2.0, Ev::Stop), (2.2, Ev::Start), (2.3, Ev::Stall(0.4))]),
    ];
    assert_window_shimmer_cases(cases);
}

#[ignore = "exhaustive walk; run with --ignored"]
#[test]
fn a_shimmer_through_every_real_window_case_stays_in_step() {
    let s = Shimmer { since: -0.8, band: 140.0, ring: true, tail: true, zoom: 1.6, pad: 40.0, ..base() };
    #[allow(clippy::type_complexity)]
    let mut cases: Vec<(String, Shimmer, Vec<(f64, Ev)>)> = Vec::new();
    for lit_at in [0.3, 1.6, 2.9] {
        cases.push((format!("lit_at={lit_at}"), Shimmer { lit_at, ..s }, vec![]));
        cases.push((format!("lit_at={lit_at} covered"), Shimmer { lit_at, ..s }, vec![(lit_at - 0.2, Ev::Covered(0.5))]));
    }
    for at in [0.5, 1.7, 2.0] {
        for g in [0.2, 0.6, 3.0] {
            cases.push((format!("stall at={at} g={g}"), s, vec![(at, Ev::Stall(g))]));
        }
        for g in [0.3, 2.0, 6.0] {
            cases.push((format!("covered at={at} g={g}"), s, vec![(at, Ev::Covered(g))]));
            cases.push((format!("restart covered at={at} g={g}"), s, vec![(at, Ev::RestartCovered(g))]));
        }
        for off in [0.02, 0.2] {
            cases.push((format!("restart at={at} off={off} stall"), s, vec![(at, Ev::Stop), (at + off, Ev::Start), (at + off + 0.1, Ev::Stall(0.4))]));
        }
    }
    assert_window_shimmer_cases(cases);
}

/// Drives `rt` like a window: a frame every 1/120 s while it animates, otherwise asleep until
/// its wake deadline. The app clock follows the host clock; the view commits only at `events`
/// (host time, change to the state).
#[allow(clippy::type_complexity)]
fn host(rt: &mut Runtime<Shimmer>, until: f64, events: &mut Vec<(f64, fn(&mut Shimmer))>) -> f32 {
    let mut worst = 0.0f32;
    let mut dt: f64 = 1.0 / 120.0;
    while rt.clock < until {
        let next = events.first().map_or(f64::INFINITY, |e| e.0);
        let dt_now = dt.min((next - rt.clock).max(0.0));
        rt.state.now = rt.clock + dt_now;
        if events.first().is_some_and(|e| e.0 <= rt.clock + dt_now + 1e-9) {
            let (_, f) = events.remove(0);
            f(&mut rt.state);
            rt.state.since = if rt.state.on && rt.state.since < 0.0 { rt.state.now } else { rt.state.since };
            rt.invalidate();
        }
        let animating = rt.frame(dt_now);
        worst = worst_of(rt, worst);
        dt = if animating { 1.0 / 120.0 } else { rt.wake_deadline().map_or(0.25, |d| (d - rt.clock).max(1.0 / 120.0)) };
    }
    worst
}

#[test]
fn a_shimmer_on_a_sleeping_host_keeps_its_bright_copy_on_the_label() {
    let mut bad = Vec::new();
    for zoom in [1.0f32, 1.6] {
        for gap in [0.05f64, 0.4, 1.3] {
            for stop_at in [0.7f64, 1.6, 2.05] {
                let s = Shimmer { since: -0.8, ring: true, band: 140.0, tail: true, zoom, ..base() };
                let mut rt = shimmer_rt(s);
                rt.frame(0.0);
                #[allow(clippy::type_complexity)]
                let mut events: Vec<(f64, fn(&mut Shimmer))> = vec![
                    (stop_at, |s| s.on = false),
                    (stop_at + gap, |s| { s.on = true; s.since = -1.0; }),
                    (stop_at + gap + 1.1, |s| s.zoom += 0.0),
                ];
                let w = host(&mut rt, stop_at + gap + 3.0 * period(&s), &mut events);
                if w.abs().is_nan() || w.abs() >= GLYPH_PX { bad.push((zoom, gap, stop_at, w)); }
            }
        }
    }
    assert!(bad.is_empty(), "the bright copy drifts off the label on a sleeping host (zoom, gap, stopped at, px): {bad:?}");
}
#[test]
fn finite_slide_shimmer_plays_n_times_rests_idle_replays_on_key_and_respects_reduced_motion() {
    struct S { key: u32, times: u32, reduced: bool }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.reduced_motion(s.reduced);
        let spec = rune_motion::LoopSpec::slide(0.5, [-1.0, 0.0], [3.0, 0.0]).easing(rune_motion::Easing::LINEAR);
        let bar = el().key(format!("bar-{}", s.key)).w(25.0).h(8.0).fill(Color::WHITE)
            .looping(spec).loop_times(s.times);
        let spin = el().key("spin").size(12.0, 12.0).fill(Color::WHITE)
            .looping(rune_motion::LoopSpec::rotation(1.0)).loop_times(1);
        col().size(120.0, 40.0).child(el().size(100.0, 8.0).clip_soft(0.0).child(bar))
            .children((s.key == 99).then_some(spin))
    }
    let bar = |rt: &Runtime<S>, key: u32| {
        let k = format!("bar-{key}");
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(k.as_str())).unwrap()
    };

    // 1. times = 2 sweeps twice (1.0 s total), then rests at `to` (x = 75.0) and goes idle.
    let mut rt = Runtime::new(S { key: 0, times: 2, reduced: false }, view, (120.0, 40.0), Env::new(true, 1.0));
    assert!(rt.frame(0.0));
    assert!((bar(&rt, 0).rect[0] - (-25.0)).abs() < 0.05);
    assert!(rt.frame(0.25));
    assert!((bar(&rt, 0).rect[0] - 25.0).abs() < 0.05, "midpoint of sweep 1");
    assert!(rt.frame(0.25));
    assert!((bar(&rt, 0).rect[0] - (-25.0)).abs() < 0.05, "wraps into sweep 2");
    assert!(rt.frame(0.25));
    assert!((bar(&rt, 0).rect[0] - 25.0).abs() < 0.05, "midpoint of sweep 2");
    assert!(!rt.frame(0.25), "finishes after 2 periods and stops asking for frames");
    assert_eq!(rt.wake_deadline(), None);
    assert!((bar(&rt, 0).rect[0] - 75.0).abs() < 0.05, "rests at end pose `to`");
    assert_eq!(bar(&rt, 0).loop_phase, Some(1.0));

    // 2. A new key replays the finite slide from the start.
    rt.update(|s, _| s.key = 1);
    assert!(rt.frame(0.0));
    assert!((bar(&rt, 1).rect[0] - (-25.0)).abs() < 0.05, "replays on new key");

    // 3. times = 0 rests immediately at `to` with zero active frames.
    let mut zero = Runtime::new(S { key: 0, times: 0, reduced: false }, view, (120.0, 40.0), Env::new(true, 1.0));
    assert!(!zero.frame(0.0));
    assert_eq!(zero.wake_deadline(), None);
    assert!((bar(&zero, 0).rect[0] - 75.0).abs() < 0.05);

    // 4. Reduce Motion lands immediately at `to` with phase 1.0 and sleeps.
    let mut reduced = Runtime::new(S { key: 0, times: 2, reduced: true }, view, (120.0, 40.0), Env::new(true, 1.0));
    assert!(!reduced.frame(0.0));
    assert_eq!(reduced.wake_deadline(), None);
    assert!((bar(&reduced, 0).rect[0] - 75.0).abs() < 0.05);
    assert_eq!(bar(&reduced, 0).loop_phase, Some(1.0));

    // 5. Non-slide loops ignore `.loop_times(n)`.
    let mut spin = Runtime::new(S { key: 99, times: 0, reduced: false }, view, (120.0, 40.0), Env::new(true, 1.0));
    assert!(spin.frame(0.0));
    assert!(spin.frame(5.0), "rotation ignores loop_times and stays active");
}

#[test]
fn counter_sliding_shimmer_preserves_ancestor_offset_snap_and_binade_alignment() {
    #[derive(Clone, Copy)]
    struct State {
        x: f32,
        y: f32,
        off: [f32; 2],
        animate_off: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let font = TextStyle::new(13.0, 400.0);
        let band = 48.0;
        let label_w = 180.0;
        let spec = |a: f32, b: f32| {
            rune_motion::LoopSpec::slide(0.8, [a, 0.0], [b, 0.0]).easing(rune_motion::Easing::LINEAR)
        };
        let lit = el()
            .key("lit")
            .absolute(0.0, 0.0)
            .w(band)
            .h_full()
            .looping(spec(1.0, -label_w / band))
            .child(text("Waiting for subagents").key("lit-text").font(font).color(LIT).w(label_w).absolute(0.0, 0.0));
        let sheen = el()
            .key("sheen")
            .absolute(0.0, 0.0)
            .w(band)
            .h_full()
            .clip_fade(band / 2.0, 0.0, band / 2.0, 0.0)
            .looping(spec(-1.0, label_w / band))
            .child(lit);
        let label = el()
            .key("label")
            .absolute(s.x, s.y)
            .size(label_w, 20.0)
            .child(text("Waiting for subagents").key("base-text").font(font).color(DIM).w(label_w).absolute(0.0, 0.0))
            .child(sheen);
        let mut carrier = el().key("carrier").size(760.0, 80.0).offset(s.off[0], s.off[1]);
        if s.animate_off {
            carrier = carrier.offset_motion(rune_motion::Spring::new(0.25, 0.0));
        }
        el().size(760.0, 80.0).child(carrier.child(label))
    }

    let glyph_delta_xy = |rt: &Runtime<State>| -> (usize, f32, f32) {
        let srgb = rt.srgb_blend();
        let glyphs = |c: Color| {
            let want = if srgb { c.premul_srgb(1.0) } else { c.premul(1.0) };
            rt.instances
                .iter()
                .filter(|i| i.kind() == Some(crate::render::Kind::Glyph) && (i.fill[0] - want[0]).abs() < 0.02 && (i.fill[1] - want[1]).abs() < 0.02)
                .map(|i| i.rect)
                .collect::<Vec<_>>()
        };
        let (dim, lit) = (glyphs(DIM), glyphs(LIT));
        let (mut max_dx, mut max_dy) = (0.0f32, 0.0f32);
        for l in &lit {
            let best = dim
                .iter()
                .filter(|d| (d[2] - l[2]).abs() < 0.01 && (d[3] - l[3]).abs() < 0.01)
                .min_by(|a, b| ((l[0] - a[0]).hypot(l[1] - a[1])).total_cmp(&(l[0] - b[0]).hypot(l[1] - b[1])));
            let Some(d) = best else {
                panic!("every lit glyph must match a base glyph of identical raster size: lit={l:?}");
            };
            max_dx = max_dx.max((l[0] - d[0]).abs());
            max_dy = max_dy.max((l[1] - d[1]).abs());
        }
        (lit.len(), max_dx, max_dy)
    };

    // 1. Fractional ancestor El::offset + 256/512 pt binade crossings.
    for scale in [1.0f32, 1.5, 2.0] {
        for (x, y, off) in [
            (24.0f32, 12.0f32, [0.35f32, 0.35f32]),
            (244.25, 14.25, [0.0, 0.0]),
            (250.25, 14.25, [0.3, -0.3]),
            (496.25, 14.25, [0.0, 0.0]),
            (504.25, 14.25, [0.27, 0.33]),
        ] {
            let mut rt = Runtime::new(
                State { x, y, off, animate_off: false },
                view,
                (760.0, 80.0),
                Env::new(true, scale),
            );
            rt.set_font_smoothing(crate::FontSmoothing::WindfoilChromium);
            rt.frame(0.0);
            let mut seen_lit = 0usize;
            for _ in 0..48 {
                rt.frame(1.0 / 60.0);
                let (n, dx, dy) = glyph_delta_xy(&rt);
                seen_lit += n;
                assert_eq!(dx, 0.0, "scale {scale} x={x} off={off:?}: lit glyph X drifted by {dx} px");
                assert_eq!(dy, 0.0, "scale {scale} x={x} off={off:?}: lit glyph Y drifted by {dy} px");
            }
            assert!(seen_lit > 0, "scale {scale} x={x}: expected lit glyphs during sweep");
        }
    }

    // 2. Animating ancestor offset while shimmer sweeps across the 256 pt binade.
    let mut anim = Runtime::new(
        State { x: 244.25, y: 12.25, off: [0.0, 0.0], animate_off: true },
        view,
        (760.0, 80.0),
        Env::new(true, 2.0),
    );
    anim.set_font_smoothing(crate::FontSmoothing::WindfoilChromium);
    anim.frame(0.0);
    anim.update(|s, _| s.off = [14.35, 3.35]);
    let mut seen_anim = 0usize;
    for _ in 0..40 {
        anim.frame(1.0 / 60.0);
        let (n, dx, dy) = glyph_delta_xy(&anim);
        seen_anim += n;
        assert!(dx <= 1e-4 && dy <= 1e-4, "animating ancestor offset split lit from base: dx={dx} dy={dy}");
    }
    assert!(seen_anim > 0, "expected lit glyphs while ancestor offset animates");
}

#[test]
fn counter_sliding_shimmer_keeps_loop_vis_consistent_across_sweep_bounds() {
    fn clipped_shimmer(_: &(), _: &mut Cx<()>) -> El {
        let font = TextStyle::new(13.0, 400.0);
        let band = 40.0;
        let label_w = 120.0;
        let spec = |a: f32, b: f32| {
            rune_motion::LoopSpec::slide(1.0, [a, 0.0], [b, 0.0]).easing(rune_motion::Easing::LINEAR)
        };
        let lit = el()
            .key("lit")
            .absolute(0.0, 0.0)
            .w(band)
            .h_full()
            .looping(spec(1.5, -(label_w + band * 0.5) / band))
            .child(text("Waiting for subagents").font(font).color(LIT).w(label_w).absolute(0.0, 0.0));
        let sheen = el()
            .key("sheen")
            .absolute(0.0, 0.0)
            .w(band)
            .h_full()
            .clip_fade(band / 2.0, 0.0, band / 2.0, 0.0)
            .looping(spec(-1.5, (label_w + band * 0.5) / band))
            .child(lit);
        // Tightly clipped label at x = 0: at sweep start (-1.5*band) and end (label_w + 0.5*band),
        // sheen sits wholly outside both the label clip and the viewport, while its resting home
        // remains onscreen. Both sheen and lit must stay loop-visible consistently across the sweep.
        el().size(120.0, 32.0).child(
            el().key("label")
                .size(label_w, 24.0)
                .clip_soft(0.0)
                .child(text("Waiting for subagents").font(font).color(DIM).w(label_w).absolute(0.0, 0.0))
                .child(sheen),
        )
    }

    let vp = [0.0, 0.0, 120.0, 32.0];
    let mut rt = Runtime::new((), clipped_shimmer, (120.0, 32.0), Env::new(true, 1.0));
    for step in 0..=20 {
        let dt = if step == 0 { 0.0 } else { 0.05 };
        assert!(rt.frame(dt), "step {step}: clipped shimmer must remain active across entire sweep");
        let find = |key: &str| rt.tree.find_slot(|n| n.path.ends_with(key)).unwrap();
        let (label, sheen, lit) = (find("/label"), find("/sheen"), find("/lit"));
        assert_eq!(
            paint::state::PaintState::slide_counter_parent(&rt.tree.nodes, &rt.motion, lit),
            Some(sheen),
            "step {step}: lit must resolve sheen as its counter-slide parent",
        );
        let rect_px = |idx: usize| {
            let d = rt.paint.drawn[idx];
            [d[0], d[1], d[0] + d[2], d[1] + d[3]]
        };
        let outer_clip = rt.paint.inh_paint_clip_of(&rt.paint.inh_scratch[label]);
        let sheen_vis = paint::build::pose::loop_visible(
            &rt.tree.nodes, &rt.scene, sheen, None, rect_px(sheen), outer_clip, outer_clip, vp, 0.0, 1.0, None, false,
        );
        let lit_vis = paint::build::pose::loop_visible(
            &rt.tree.nodes, &rt.scene, lit, Some(sheen), rect_px(lit), outer_clip, outer_clip, vp, 0.0, 1.0, None, false,
        );
        assert!(sheen_vis, "step {step}: sheen must stay loop-visible across sweep bounds");
        assert_eq!(lit_vis, sheen_vis, "step {step}: lit loop_vis must match sheen across sweep bounds");
    }
}

#[test]
fn finite_slide_with_mirror_in_rtl_reverses_only_in_rtl() {
    #[derive(Clone, Copy)]
    struct Cfg {
        dir: crate::Direction,
        mirror: bool,
    }
    fn view(s: &Cfg, _: &mut Cx<Cfg>) -> El {
        let spec = rune_motion::LoopSpec::slide(1.0, [0.0, 0.0], [-1.0, 0.0])
            .easing(rune_motion::Easing::LINEAR);
        let mut bar = el()
            .key("bar")
            .w_frac(1.0)
            .h_full()
            .fill(Color::WHITE)
            .looping(spec)
            .loop_times(1);
        if s.mirror {
            bar = bar.mirror_in_rtl();
        }
        crate::row()
            .size(100.0, 8.0)
            .dir(s.dir)
            .clip_soft(0.0)
            .child(bar)
    }
    let bar = |rt: &Runtime<Cfg>| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("bar"))
            .unwrap()
    };

    // LTR with mirror_in_rtl slides left (visible shrinks toward left edge x = 0).
    let mut ltr = Runtime::new(
        Cfg { dir: crate::Direction::Ltr, mirror: true },
        view,
        (100.0, 8.0),
        Env::new(true, 1.0),
    );
    assert!(ltr.frame(0.0));
    assert!((bar(&ltr).visible[0] - 0.0).abs() < 0.05);
    assert!((bar(&ltr).visible[2] - 100.0).abs() < 0.05);
    assert!(ltr.frame(0.5));
    assert!((bar(&ltr).visible[0] - 0.0).abs() < 0.05);
    assert!((bar(&ltr).visible[2] - 50.0).abs() < 0.05);
    assert!(!ltr.frame(0.5));
    assert!((bar(&ltr).visible[2] - 0.0).abs() < 0.05);

    // RTL with mirror_in_rtl slides right (visible shrinks toward right start edge x = 100).
    let mut rtl = Runtime::new(
        Cfg { dir: crate::Direction::Rtl, mirror: true },
        view,
        (100.0, 8.0),
        Env::new(true, 1.0),
    );
    assert!(rtl.frame(0.0));
    assert!((bar(&rtl).visible[0] - 0.0).abs() < 0.05);
    assert!((bar(&rtl).visible[2] - 100.0).abs() < 0.05);
    assert!(rtl.frame(0.5));
    assert!((bar(&rtl).rect[0] - 50.0).abs() < 0.05, "mirrored slide shifts right in RTL: {:?}", bar(&rtl).rect);
    assert!((bar(&rtl).visible[0] - 50.0).abs() < 0.05);
    assert!((bar(&rtl).visible[2] - 50.0).abs() < 0.05);
    assert!(!rtl.frame(0.5));
    assert!((bar(&rtl).visible[2] - 0.0).abs() < 0.05);

    // RTL without mirror_in_rtl keeps physical X direction (slides left).
    let mut unmirrored = Runtime::new(
        Cfg { dir: crate::Direction::Rtl, mirror: false },
        view,
        (100.0, 8.0),
        Env::new(true, 1.0),
    );
    assert!(unmirrored.frame(0.0));
    assert!(unmirrored.frame(0.5));
    assert!((bar(&unmirrored).rect[0] - (-50.0)).abs() < 0.05);
}
