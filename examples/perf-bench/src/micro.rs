//! Text shaping/wrapping, caret movement, and point hit-test microbenchmarks.

use std::hint::black_box;

use rune::text::{TextSystem, move_line};
use rune::{Color, Cx, El, Env, Runtime, ScrollSpec, TextStyle, col, el, row, text};

use crate::report::{BenchResult, measure};

const PARAGRAPH: &str = "Amber lantern orchard quiet harbor, copper meadow signal drift under a \
    steady coastal breeze. Pebble willow ember tide along the breakwater while the text shaper \
    measures clusters, resolves font fallback, breaks wrapped lines, and computes glyph runs \
    deterministically across desktop platforms. Juniper kestrel lumen and nimbus opal prism keep \
    line metrics stable during interactive resizing and caret navigation.";

fn warmed_text() -> TextSystem {
    let mut ts = TextSystem::default();
    ts.set_respect_user_font_smoothing(false);
    let _ = ts.layout_rich("Warm fonts", &[], TextStyle::new(14.0, 400.0), 2.0, None);
    for _ in 0..3 {
        ts.end_commit();
    }
    ts
}

// ── micro_point_hit ──────────────────────────────────────────────────────────

struct HitState {
    rows: usize,
}

fn hit_view(s: &HitState, _: &mut Cx<HitState>) -> El {
    let rows = (0..s.rows).map(|i| {
        row()
            .key(format!("hit-row-{i}"))
            .w_full()
            .h(24.0)
            .px(8.0)
            .gap(8.0)
            .center_y()
            .fill(Color::WHITE.alpha(0.03))
            .on_press(|_: &mut HitState| {})
            .child(
                el().size(12.0, 12.0)
                    .radius(6.0)
                    .fill(Color::WHITE.alpha(0.3)),
            )
            .child(
                text(format!("Hit target row {i:03} with label"))
                    .font(TextStyle::new(12.0, 400.0))
                    .color(Color::WHITE),
            )
    });
    col().w_full().h_full().fill(Color::BLACK).child(
        col()
            .key("hit-scroll")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(col().w_full().children(rows)),
    )
}

pub(crate) fn run_micro_point_hit(runs: usize) -> BenchResult {
    let mut rt = Runtime::with_text(
        HitState { rows: 240 },
        hit_view,
        (960.0, 720.0),
        Env::new(true, 2.0),
        warmed_text(),
    );
    rt.frame(0.0);
    for _ in 0..20 {
        if !rt.frame(1.0 / 120.0) {
            break;
        }
    }
    const OPS: usize = 256;
    let elements = rt.elements().len();
    measure(
        "micro_point_hit",
        "micro",
        "ns",
        3,
        runs,
        OPS,
        |step| {
            for k in 0..OPS {
                let x = 32.0 + (((step * 17 + k * 29) % 860) as f32);
                let y = 12.0 + (((step * 13 + k * 19) % 690) as f32);
                let picked = rt.element_at(x, y);
                black_box(picked);
            }
        },
        format!("{elements} mounted elements"),
    )
}

// ── micro_warm_shape ─────────────────────────────────────────────────────────

pub(crate) fn run_micro_warm_shape(runs: usize) -> BenchResult {
    let mut ts = warmed_text();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let _ = ts.layout_rich(PARAGRAPH, &[], style, 2.0, Some(960.0));
    const OPS: usize = 512;
    measure(
        "micro_warm_shape",
        "micro",
        "ns",
        3,
        runs,
        OPS,
        |_| {
            for _ in 0..OPS {
                let layout = ts.layout_rich(PARAGRAPH, &[], style, 2.0, Some(960.0));
                black_box(layout.len());
            }
        },
        "cached paragraph lookup".into(),
    )
}

// ── micro_cold_wrap ──────────────────────────────────────────────────────────

pub(crate) fn run_micro_cold_wrap(runs: usize) -> BenchResult {
    let mut ts = warmed_text();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    // Prebuild distinct strings so every measured op misses the layout cache without timing
    // string formatting inside the loop.
    let total = (runs + 4) * 32;
    let corpus: Vec<String> = (0..total)
        .map(|i| format!("[{i:04}] {PARAGRAPH}"))
        .collect();
    let mut cursor = 0usize;
    const OPS: usize = 16;
    measure(
        "micro_cold_wrap",
        "micro",
        "us",
        2,
        runs,
        OPS,
        |_| {
            for _ in 0..OPS {
                let idx = cursor % corpus.len();
                cursor += 1;
                let layout = ts.layout_rich(&corpus[idx], &[], style, 2.0, Some(840.0));
                black_box(layout.len());
            }
            ts.end_commit();
        },
        "uncached paragraph shape + wrap".into(),
    )
}

// ── micro_rewrap ─────────────────────────────────────────────────────────────

pub(crate) fn run_micro_rewrap(runs: usize) -> BenchResult {
    let mut ts = warmed_text();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    // Prime the shaped run once; sweeping distinct widths exercises shape-reuse line rebreaking.
    let _ = ts.layout_rich(PARAGRAPH, &[], style, 2.0, Some(960.0));
    let mut step_w = 0usize;
    const OPS: usize = 32;
    measure(
        "micro_rewrap",
        "micro",
        "us",
        2,
        runs,
        OPS,
        |_| {
            for _ in 0..OPS {
                let width = 420.0 + ((step_w * 7) % 520) as f32;
                step_w += 1;
                let layout = ts.layout_rich(PARAGRAPH, &[], style, 2.0, Some(width));
                black_box(layout.len());
            }
            ts.end_commit();
        },
        "width-change rebreak on shaped paragraph".into(),
    )
}

// ── micro_caret_move ─────────────────────────────────────────────────────────

pub(crate) fn run_micro_caret_move(runs: usize) -> BenchResult {
    let mut ts = warmed_text();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let doc = format!("{PARAGRAPH}\n{PARAGRAPH}\n{PARAGRAPH}");
    let layout = ts.layout_rich(&doc, &[], style, 2.0, Some(720.0));
    let mut byte = 0usize;
    let mut goal: Option<f32> = None;
    let mut down = true;
    const OPS: usize = 256;
    measure(
        "micro_caret_move",
        "micro",
        "ns",
        3,
        runs,
        OPS,
        |_| {
            for _ in 0..OPS {
                match move_line(&layout, byte, down, goal) {
                    Some((next_byte, next_goal)) => {
                        if next_byte == byte {
                            down = !down;
                        } else {
                            byte = next_byte;
                            goal = Some(next_goal);
                        }
                    }
                    None => {
                        down = !down;
                    }
                }
                black_box(byte);
            }
        },
        "vertical caret navigation across wrapped lines".into(),
    )
}
