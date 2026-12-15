use std::rc::Rc;

use crate::{Color, Cx, El, Env, Family, GridRow, Runtime, Span, TextStyle, col, grid};

const COLS: u16 = 200;
const ROWS: usize = 50;
const PINNED_CELLS: usize = 170;
const CELL_W: f32 = 8.0;
const CELL_H: f32 = 18.0;
const HEBREW: [&str; 27] = [
    "א", "ב", "ג", "ד", "ה", "ו", "ז", "ח", "ט", "י", "ך", "כ", "ל", "ם", "מ", "ן", "נ", "ס", "ע",
    "ף", "פ", "ץ", "צ", "ק", "ר", "ש", "ת",
];

struct TerminalScreen {
    rows: Vec<Rc<GridRow>>,
}

fn view(s: &TerminalScreen, _: &mut Cx<TerminalScreen>) -> El {
    let w = f32::from(COLS) * CELL_W;
    let h = ROWS as f32 * CELL_H;
    col()
        .w_full()
        .h_full()
        .child(grid(COLS, CELL_W, CELL_H, s.rows.clone()).w(w).h(h))
}

fn menlo_style() -> TextStyle {
    TextStyle {
        family: Family::Named("Menlo"),
        ..TextStyle::new(13.0, 400.0).lh(CELL_H)
    }
}

/// Full geometry signature independent of atlas mask placement.
fn placed_full<S: 'static>(rt: &Runtime<S>) -> Vec<String> {
    rt.instances
        .iter()
        .map(|i| {
            let k = i.params[1];
            let extra = if k == crate::render::KIND_SEGMENT {
                (i.radii, [0.0; 2])
            } else if k == crate::render::KIND_TRIANGLE {
                (i.radii, [i.uv[0], i.uv[1]])
            } else {
                ([0.0; 4], [0.0; 2])
            };
            format!("{:?}", (i.rect, extra, i.fill, k, i.clip, i.fade))
        })
        .collect()
}

fn ascii_row(id: usize) -> Rc<GridRow> {
    let style = menlo_style();
    let prefix = format!("[{id:03}] user@host ~/src/rune $ cargo test --lib grid_row_perf ");
    let pad = usize::from(COLS).saturating_sub(prefix.len());
    let mut line = String::with_capacity(usize::from(COLS));
    line.push_str(&prefix);
    for i in 0..pad {
        line.push((b'a' + ((id + i) % 26) as u8) as char);
    }
    let accent = Color { r: 0.35, g: 0.85, b: 0.55, a: 1.0 };
    let dim = Color { r: 0.65, g: 0.70, b: 0.80, a: 1.0 };
    let bg = Color { r: 0.10, g: 0.14, b: 0.22, a: 1.0 };
    Rc::new(
        GridRow::new(
            line,
            vec![
                Span::new(0, 5).color(accent),
                Span::new(6, 20).color(dim),
            ],
            style,
        )
        .fill(0, 5, bg),
    )
}

fn hebrew_pinned_row(id: usize) -> Rc<GridRow> {
    let style = menlo_style();
    let template = id % 16;
    let prefix = format!("row-{template:02} | pinned-hebrew-cells ");
    let pad = usize::from(COLS).saturating_sub(prefix.len());
    let mut base = String::with_capacity(usize::from(COLS));
    base.push_str(&prefix);
    for _ in 0..pad {
        base.push(' ');
    }
    let accent = Color { r: 0.85, g: 0.55, b: 0.25, a: 1.0 };
    let bg = Color { r: 0.12, g: 0.16, b: 0.24, a: 1.0 };
    let mut row = GridRow::new(base, vec![Span::new(0, 6).color(accent)], style).fill(0, 6, bg);
    let start_col = COLS - PINNED_CELLS as u16;
    for c in 0..PINNED_CELLS {
        let ch = HEBREW[(id + c) % HEBREW.len()];
        row = row.cell(start_col + c as u16, 1, ch, style, Color::WHITE);
    }
    Rc::new(row)
}

#[test]
fn grid_200x50_ascii_rotating_rows_reuses_layouts_with_zero_reshapes() {
    const POOL: usize = ROWS + 8;
    let size = (f32::from(COLS) * CELL_W, ROWS as f32 * CELL_H);
    let initial: Vec<_> = (0..ROWS).map(ascii_row).collect();
    let mut rt = Runtime::new(TerminalScreen { rows: initial }, view, size, Env::new(true, 2.0));

    rt.frame(0.0);
    assert!(
        rt.stats.shaped <= 64,
        "frame 0 ASCII 200x50 should shape <= 64 layouts, got {}",
        rt.stats.shaped,
    );
    assert_eq!(rt.text.cached_layout_count(), 0);

    for frame in 1..=40usize {
        let next: Vec<_> = (0..ROWS).map(|r| ascii_row((frame + r) % POOL)).collect();
        rt.update(|s, _| s.rows = next);
        rt.frame(frame as f64 / 60.0);
        if frame >= 9 {
            assert_eq!(
                rt.stats.shaped, 0,
                "frame {frame} rotating new Rc<GridRow>s must reshape 0 layouts",
            );
        }
    }

    // Unchanged frame after rotation also performs zero reshapes.
    rt.invalidate();
    rt.frame(41.0 / 60.0);
    assert_eq!(rt.stats.shaped, 0, "unchanged ASCII grid frame must reshape 0 layouts");
    assert!(
        rt.text.glyph_cache.len() <= 128,
        "expected <= 128 glyph_cache entries, got {}",
        rt.text.glyph_cache.len(),
    );
    assert_eq!(rt.text.cached_layout_count(), 0);

    let fresh_rows: Vec<_> = (0..ROWS).map(|r| ascii_row((40 + r) % POOL)).collect();
    let mut fresh = Runtime::new(TerminalScreen { rows: fresh_rows }, view, size, Env::new(true, 2.0));
    fresh.frame(0.0);
    assert_eq!(
        placed_full(&rt),
        placed_full(&fresh),
        "cached ASCII GridRow paint must match fresh paint pixel-for-pixel",
    );
}

#[test]
fn grid_200x50_hebrew_pinned_cells_reuses_layouts_with_zero_reshapes() {
    let size = (f32::from(COLS) * CELL_W, ROWS as f32 * CELL_H);
    let initial: Vec<_> = (0..ROWS).map(hebrew_pinned_row).collect();
    let mut rt = Runtime::new(TerminalScreen { rows: initial }, view, size, Env::new(true, 2.0));

    rt.frame(0.0);
    assert!(
        rt.stats.shaped <= 64,
        "frame 0 Hebrew 200x50 (8,550 cells+lines) should shape <= 64 layouts, got {}",
        rt.stats.shaped,
    );
    assert_eq!(rt.text.cached_layout_count(), 0);

    for frame in 1..=40usize {
        let next: Vec<_> = (0..ROWS).map(|r| hebrew_pinned_row(frame + r)).collect();
        rt.update(|s, _| s.rows = next);
        rt.frame(frame as f64 / 60.0);
        if frame >= 9 {
            assert_eq!(
                rt.stats.shaped, 0,
                "frame {frame} rotating 50 new Rc<GridRow>s (8,500 pinned Hebrew cells) must reshape 0 layouts",
            );
        }
    }

    // Unchanged frame after rotation also performs zero reshapes.
    rt.invalidate();
    rt.frame(41.0 / 60.0);
    assert_eq!(rt.stats.shaped, 0, "unchanged Hebrew grid frame must reshape 0 layouts");
    assert!(
        rt.text.glyph_cache.len() <= 128,
        "expected <= 128 glyph_cache entries (down from 8,550), got {}",
        rt.text.glyph_cache.len(),
    );
    assert_eq!(rt.text.cached_layout_count(), 0);

    let fresh_rows: Vec<_> = (0..ROWS).map(|r| hebrew_pinned_row(40 + r)).collect();
    let mut fresh = Runtime::new(TerminalScreen { rows: fresh_rows }, view, size, Env::new(true, 2.0));
    fresh.frame(0.0);
    assert_eq!(
        placed_full(&rt),
        placed_full(&fresh),
        "cached Hebrew pinned-cell GridRow paint must match fresh paint pixel-for-pixel",
    );
}
