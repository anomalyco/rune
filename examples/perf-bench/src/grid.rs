//! 13,000-cell (260 rows x 50 cols) virtualized and eager 2D grid rebuild benchmarks.

use std::borrow::Cow;
use std::hint::black_box;

use rune::text::TextSystem;
use rune::{Color, Cx, El, Env, Runtime, ScrollSpec, TextStyle, col, row, text};

use crate::report::{BenchResult, measure};

const BG: Color = Color {
    r: 0.015,
    g: 0.017,
    b: 0.022,
    a: 1.0,
};
const CELL_BG: Color = Color {
    r: 0.05,
    g: 0.058,
    b: 0.075,
    a: 1.0,
};
const CELL_HI: Color = Color {
    r: 0.14,
    g: 0.24,
    b: 0.42,
    a: 1.0,
};
const GRID_ROWS: usize = 260;
const GRID_COLS: usize = 50;
const GRID_CELLS: usize = GRID_ROWS * GRID_COLS;
const CELL_W: f32 = 64.0;
const CELL_H: f32 = 28.0;

struct GridState {
    keys: Vec<String>,
    labels: Vec<String>,
    tick: u64,
    virtualized: bool,
}

fn warmed_fonts() -> TextSystem {
    let mut fonts = TextSystem::default();
    fonts.set_respect_user_font_smoothing(false);
    fonts.layout_rich("Warm fonts", &[], TextStyle::new(11.0, 400.0), 2.0, None);
    for _ in 0..3 {
        fonts.end_commit();
    }
    fonts
}

fn grid_cell(label: &str, active: bool) -> El {
    row()
        .size(CELL_W, CELL_H)
        .px(4.0)
        .center_y()
        .radius(3.0)
        .fill(if active { CELL_HI } else { CELL_BG })
        .child(
            text(label)
                .font(TextStyle::new(11.0, 400.0))
                .color(Color::WHITE)
                .truncate(),
        )
}

fn grid_view(s: &GridState, _: &mut Cx<GridState>) -> El {
    let active_idx = (s.tick as usize) % GRID_CELLS;
    let body = if s.virtualized {
        col()
            .key("grid-virt")
            .w_full()
            .gap(2.0)
            .virtual_grid(
                GRID_CELLS,
                (CELL_W, CELL_H),
                |s: &GridState, i| Cow::Borrowed(s.keys[i].as_str()),
                |s: &GridState, i| {
                    let active = i == (s.tick as usize) % GRID_CELLS;
                    grid_cell(&s.labels[i], active)
                },
            )
            .virtual_grid_cols(GRID_COLS)
            .virtual_rows_version(0u64)
    } else {
        col()
            .key("grid-eager")
            .gap(2.0)
            .children((0..GRID_ROWS).map(|r| {
                let base = r * GRID_COLS;
                row()
                    .key(format!("gr-{r}"))
                    .gap(2.0)
                    .children((0..GRID_COLS).map(|c| {
                        let idx = base + c;
                        grid_cell(&s.labels[idx], idx == active_idx).key(s.keys[idx].as_str())
                    }))
            }))
    };

    col().w_full().h_full().fill(BG).child(
        col()
            .key("grid-scroll")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(body),
    )
}

pub(crate) fn run_grid_13k(virtualized: bool, runs: usize) -> BenchResult {
    let (name, eff_runs, warmup) = if virtualized {
        ("grid_13k_virt", runs, 3)
    } else {
        ("grid_13k_eager", runs.min(5).max(1), 1)
    };
    let keys = (0..GRID_CELLS).map(|i| format!("g-{i}")).collect();
    let labels = (0..GRID_CELLS)
        .map(|i| format!("R{}C{}", i / GRID_COLS, i % GRID_COLS))
        .collect();
    let state = GridState {
        keys,
        labels,
        tick: 0,
        virtualized,
    };
    let mut rt = Runtime::with_text(
        state,
        grid_view,
        (1280.0, 800.0),
        Env::new(true, 2.0),
        warmed_fonts(),
    );
    rt.frame(0.0);
    for _ in 0..60 {
        if !rt.frame(1.0 / 120.0) {
            break;
        }
    }
    let res = measure(
        name,
        "grid",
        "ms",
        warmup,
        eff_runs,
        1,
        |_| {
            rt.state.tick += 1;
            rt.invalidate();
            rt.frame(1.0 / 120.0);
            black_box(rt.instances().len());
        },
        String::new(),
    );
    BenchResult {
        notes: format!(
            "{GRID_ROWS}x{GRID_COLS} ({GRID_CELLS} cells), {} layout nodes",
            rt.stats.layout_nodes
        ),
        ..res
    }
}
