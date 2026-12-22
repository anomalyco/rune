//! A reply streaming into a pinned timeline at any pace: the climb is steady, not one kick per
//! line or per word.
use super::*;
use crate::el::{GrowthSpec, ScrollSpec};

const WORDS: &[&str] = &[
    "the", "follower", "keeps", "pace", "with", "whatever", "arrives,", "so", "a", "slow", "reply",
    "creeps", "steadily", "and", "a", "fast", "one", "keeps", "up", "without", "kicking", "for",
    "each", "line;", "words", "fade", "in", "under", "the", "edge", "as", "they", "come,", "and",
    "nothing", "stops", "dead", "until", "the", "stream", "pauses.",
];

#[derive(Default)]
struct Chat {
    text: String,
    streaming: bool,
}

fn view(s: &Chat, _: &mut Cx<Chat>) -> El {
    let mut stack = col().key("stack").w_full().growth(GrowthSpec::default());
    for i in 0..12 {
        stack = stack.child(el().key(format!("r{i}")).w_full().h(60.0));
    }
    stack = stack.child(col().key("reply").w_full().streaming(s.streaming)
        .child(crate::el::text(s.text.clone()).wrap().w_full().reveal(0.18)));
    col().w_full().h_full().child(col().key("scroll").w_full().grow(1.0).shrink().scroll(ScrollSpec { stick_bottom: true }).child(stack))
}

/// When each word arrives, in seconds.
fn pace(name: &str, n: usize) -> Vec<f64> {
    match name {
        "slow" | "slow, wide" => (0..n).map(|i| i as f64 * 0.3).collect(),
        "medium" => (0..n).map(|i| i as f64 * 0.05).collect(),
        "fast" => (0..n).map(|i| (i / 6) as f64 / 60.0).collect(),
        // Bursts of 4–12 words a few ms apart, then pauses of 0.1–0.9 s, as real models stream.
        _ => {
            let (mut t, mut out, mut seed) = (0.0, Vec::new(), 7u32);
            let mut rand = || { seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345); (seed >> 16) as f64 / 65_536.0 };
            while out.len() < n {
                for _ in 0..4 + (rand() * 9.0) as usize { out.push(t); t += 0.012; }
                t += 0.1 + rand() * 0.8;
            }
            out.truncate(n);
            out
        }
    }
}

/// The first row's top each frame at 120 Hz while words arrive on `at`, the stream ending with
/// the last, then 1.5 s after, and how far the reply's drawn height trails its text.
fn climb(at: &[f64], width: f32) -> (Vec<f32>, Vec<f32>) {
    let mut rt = Runtime::new(Chat { text: String::new(), streaming: true }, view, (width, 400.0), Env::new(true, 2.0));
    rt.frame(0.0);
    for _ in 0..60 { rt.frame(1.0 / 120.0); }
    let top = |rt: &Runtime<Chat>| rt.elements().into_iter().find(|e| e.key.as_deref() == Some("r0")).unwrap().rect[1];
    let reply = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("reply")).unwrap().id;
    let (mut ys, mut lags, mut next, mut t) = (Vec::new(), Vec::new(), 0, 0.0);
    let end = at.last().copied().unwrap_or(0.0) + 1.5;
    while t < end {
        t += 1.0 / 120.0;
        while next < at.len() && at[next] <= t {
            if !rt.state.text.is_empty() { rt.state.text.push(' '); }
            rt.state.text.push_str(WORDS[next % WORDS.len()]);
            next += 1;
            rt.state.streaming = next < at.len();
            rt.invalidate();
        }
        rt.frame(1.0 / 120.0);
        ys.push(top(&rt));
        lags.push(rt.motion.grows.get(&reply).map_or(0.0, |g| g.target - g.h));
    }
    (ys, lags)
}

/// The streamed height lag belongs only to a row whose last visible element is the wrapped
/// text. A row that ends in an image, rule, diagram, table or code card is as tall as its layout
/// says, never shortened by an earlier paragraph's unfilled last line.
#[test]
fn only_a_row_ending_in_its_wrapped_text_holds_back_the_last_line() {
    #[derive(Default)]
    struct S {
        text: String,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let prose = || crate::el::text(s.text.clone()).wrap().w_full().reveal(0.18);
        let stack = col().key("stack").w_full().growth(GrowthSpec::default())
            .child(col().key("plain").w_full().streaming(true).child(prose()))
            .child(col().key("trailing").w_full().streaming(true).child(prose()).child(el().key("tail").w_full().h(40.0)));
        col().w_full().h_full().child(stack)
    }
    let mut rt = Runtime::new(S::default(), view, (260.0, 400.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.text = "One two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen ends short.".to_owned());
    rt.frame(0.0);
    let target = |key: &str| {
        let i = rt.tree.find_slot(|n| n.key.as_deref() == Some(key)).unwrap();
        let n = rt.tree.node(i);
        let nt = rt.node_target(i);
        (rt.motion.grows.get(&n.id).unwrap().target, nt[3] - nt[1])
    };
    let (plain, plain_h) = target("plain");
    let (trailing, trailing_h) = target("trailing");
    assert!(plain < plain_h - 1.0, "a text ending the row holds its last line's lag back: {plain} of {plain_h}");
    assert!((trailing - trailing_h).abs() < 0.5, "a row ending in another element keeps its full height: {trailing} of {trailing_h}");
}

fn assert_stream_climbs(name: &str, words: usize) {
    let at = pace(name, words);
    let (ys, lags) = climb(&at, if name.ends_with("wide") { 1000.0 } else { 420.0 });
    let steps: Vec<f32> = ys.windows(2).map(|w| w[0] - w[1]).collect();
    // (Drawn rects move in 1/128 pt steps, so a climb has to be underway to show each frame.)
    let first = steps.iter().position(|&d| d > 0.02).expect("the reply overflows");
    let last = (at[at.len() - 1] * 120.0) as usize;
    // Drawn rects move in 1/128 pt steps, so at a wide window's slowest climb a single
    // frame can round to no movement. A stop is a run of them: two quiet frames together.
    let quiet: Vec<usize> = (first..last).filter(|&k| steps[k] < 0.005).collect();
    let stalls: Vec<(usize, usize)> = quiet.windows(2).filter(|w| w[1] == w[0] + 1).map(|w| (w[0], w[1])).collect();
    assert!(stalls.is_empty(), "{name}: rests {} times, stalls at {:?}", quiet.len(), stalls);
    if name != "fast" {
        let most = lags.iter().copied().fold(0.0, f32::max);
        assert!(most < 20.0, "{name}: trails its text by {most} pt");
    }
    let landed = last + 60;
    assert!(lags[landed..].iter().all(|&l| l < 0.05), "{name}: still {} pt short 0.5 s after the last word", lags[landed]);
}

/// Once a reply overflows, a pinned timeline climbs without resting until its last word lands,
/// however fast or unevenly the words come: no stop and kick per line or per word. A steady
/// stream trails its text by under a line, and the last of it lands within half a second.
#[test]
fn a_stream_climbs_steadily_at_any_pace() {
    // A wide window's last line fills, and its reveal rises, a fraction of a point a word.
    for (name, words) in [("slow", 64), ("slow, wide", 64), ("medium", 80), ("fast", 80), ("bursty", 80)] {
        assert_stream_climbs(name, words);
    }
}

#[ignore = "exhaustive walk; run with --ignored"]
#[test]
fn a_long_stream_climbs_steadily_at_any_pace() {
    for name in ["slow", "slow, wide", "medium", "fast", "bursty"] {
        assert_stream_climbs(name, 160);
    }
}

/// Streaming table columns inside a growth row glide horizontally on an unprompted SSE commit
/// instead of snapping in a single frame.
#[test]
fn streaming_table_columns_glide_horizontally_on_unprompted_commit() {
    #[derive(Default)]
    struct S {
        wide: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let w0 = if s.wide { 220.0 } else { 80.0 };
        let spring = crate::Spring::new(0.20, 0.0);
        let row_el = crate::el::row().key("r0").w_full()
            .child(el().key("c0").w(w0).h(24.0).animate_layout().animated_changes().frame_motion(spring))
            .child(el().key("c1").grow(1.0).h(24.0).animate_layout().animated_changes().frame_motion(spring));
        let stack = col().key("stack").w_full().growth(GrowthSpec::default())
            .child(col().key("reply").w_full().streaming(true).child(row_el));
        col().w_full().h_full().child(stack)
    }
    let mut rt = Runtime::new(S::default(), view, (420.0, 200.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let x_of = |rt: &Runtime<S>| rt.elements().into_iter().find(|e| e.key.as_deref() == Some("c1")).unwrap().rect[0];
    let x0 = x_of(&rt);
    assert!((x0 - 80.0).abs() < 0.5, "initial c1 x={x0}");
    // Unprompted SSE-style commit (no tx.animate()):
    rt.state.wide = true;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let x1 = x_of(&rt);
    assert!(x1 > x0 + 0.5 && x1 < 200.0, "c1 must glide smoothly rather than snap on frame 1: x0={x0} x1={x1}");
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    let x_end = x_of(&rt);
    assert!((x_end - 220.0).abs() < 0.5, "c1 must land at 220.0: x_end={x_end}");
}
