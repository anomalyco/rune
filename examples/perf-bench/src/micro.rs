//! Text shaping/wrapping, caret movement, and point hit-test microbenchmarks.

use std::hint::black_box;

use rune::text::{TextSystem, move_line};
use rune::{Color, Cx, El, Env, Pick, Runtime, ScrollSpec, TextStyle, col, el, row, text};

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

// ── micro_point_hit / micro_point_hit_all ────────────────────────────────────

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

fn make_hit_runtime() -> Runtime<HitState> {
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
    rt
}

pub(crate) fn run_micro_point_hit(runs: usize) -> BenchResult {
    let rt = make_hit_runtime();
    const OPS: usize = 256;
    let elements = rt.elements().len();
    let pick = Pick::new().interactive(true);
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
                let picked = rt.element_at_with(x, y, pick);
                black_box(picked);
            }
        },
        format!("interactive hit-test ({elements} mounted elements)"),
    )
}

pub(crate) fn run_micro_point_hit_all(runs: usize) -> BenchResult {
    let rt = make_hit_runtime();
    const OPS: usize = 256;
    let elements = rt.elements().len();
    measure(
        "micro_point_hit_all",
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
        format!("full-tree pick including passive layers ({elements} mounted elements)"),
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
    const WARMUP: usize = 2;
    const OPS: usize = 16;
    // Strictly distinct strings across every warmup and measured op so none hit the cache.
    let total = (WARMUP + runs.max(1)) * OPS;
    let corpus: Vec<String> = (0..total)
        .map(|i| format!("[{i:06}] {PARAGRAPH}"))
        .collect();
    let mut cursor = 0usize;
    let shaped_before = ts.shaped;
    let res = measure(
        "micro_cold_wrap",
        "micro",
        "us",
        WARMUP,
        runs,
        OPS,
        |_| {
            for _ in 0..OPS {
                let layout = ts.layout_rich(&corpus[cursor], &[], style, 2.0, Some(840.0));
                cursor += 1;
                black_box(layout.len());
            }
            ts.end_commit();
        },
        "uncached paragraph shape + wrap".into(),
    );
    let shaped_delta = ts.shaped.saturating_sub(shaped_before);
    assert!(
        shaped_delta as usize >= total,
        "micro_cold_wrap expected >= {total} cold shapes, observed {shaped_delta}"
    );
    BenchResult {
        notes: format!("uncached paragraph shape + wrap ({shaped_delta} shaped)"),
        ..res
    }
}

// ── micro_rewrap ─────────────────────────────────────────────────────────────

fn rewrap_width(step: usize) -> f32 {
    // Alternate between well-separated narrow (320..480 px) and wide (800..960 px) bands so every
    // consecutive op crosses multiple line-break boundaries and misses the multi-line break-width
    // validity interval cache, while keeping every width bit-distinct across commits and staying
    // inside realistic paragraph widths.
    let pair = step / 2;
    let band = ((pair * 37) % 160) as f32;
    let sub = ((pair / 160) % 256) as f32 * 0.00390625; // exact 1/256 px shift
    let base = if step.is_multiple_of(2) {
        320.0
    } else {
        800.0
    };
    base + band + sub
}

pub(crate) fn run_micro_rewrap(runs: usize) -> BenchResult {
    let mut ts = warmed_text();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    const WARMUP: usize = 2;
    const OPS: usize = 32;
    let total_ops = (WARMUP + runs.max(1)) * OPS;
    // Prime the shaped run once at a width outside the measured sweep; every subsequent width is
    // strictly distinct and jumps across break intervals (while end_commit evicts stale widths
    // between runs) so every op rebreaks without re-shaping or hitting a cached width.
    let _ = ts.layout_rich(PARAGRAPH, &[], style, 2.0, Some(1600.0));
    let shaped_after_prime = ts.shaped;
    let rebroken_before = ts.rebroken;
    let mut width_step = 0usize;
    let res = measure(
        "micro_rewrap",
        "micro",
        "us",
        WARMUP,
        runs,
        OPS,
        |_| {
            for _ in 0..OPS {
                let width = rewrap_width(width_step);
                width_step += 1;
                let layout = ts.layout_rich(PARAGRAPH, &[], style, 2.0, Some(width));
                black_box(layout.len());
            }
            ts.end_commit();
        },
        String::new(),
    );
    let rebroken_delta = ts.rebroken.saturating_sub(rebroken_before);
    let extra_shapes = ts.shaped.saturating_sub(shaped_after_prime);
    assert!(
        rebroken_delta as usize >= total_ops,
        "micro_rewrap expected >= {total_ops} uncached rebreaks, observed {rebroken_delta} (extra_shapes={extra_shapes})"
    );
    BenchResult {
        notes: format!(
            "uncached width-change rebreak ({rebroken_delta} rebroken, {extra_shapes} extra shapes)"
        ),
        ..res
    }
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

#[cfg(test)]
#[path = "micro_tests.rs"]
mod tests;
