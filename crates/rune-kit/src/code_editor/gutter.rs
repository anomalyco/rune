//! Line-number gutter layout, soft-wrap row alignment, and active-line band geometry.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::ops::Range;
use std::rc::Rc;

use rune::{Align, Color, El, MotionIntent, Span, Spring, TextStyle, col, el, text};

use crate::Kit;
use crate::budget::Budget;
use crate::syntax::hash_of;

/// Horizontal padding inside the line-number gutter (left and right of the digits).
pub(super) const GUTTER_PAD_X: f32 = 10.0;

/// Maximum cached wrap-width entries per thread.
const MAX_WRAP_WIDTHS: usize = 64;
/// Byte budget for cached soft-wrap visual row counts.
const WRAP_ROWS_BUDGET: usize = 512 * 1024;

struct WrapRowsEntry {
    src: String,
    rows: Rc<[usize]>,
}

thread_local! {
    static WRAP_WIDTHS: RefCell<HashMap<(u64, u64), f32>> = {
        rune::register_thread_rest_hook(rest_gutter_caches);
        RefCell::new(HashMap::new())
    };
    static WRAP_ROWS: RefCell<Budget<u64, WrapRowsEntry>> = {
        RefCell::new(Budget::new(WRAP_ROWS_BUDGET))
    };
}

fn rest_gutter_caches() {
    WRAP_WIDTHS.try_with(|m| {
        if let Ok(mut m) = m.try_borrow_mut() {
            m.clear();
            m.shrink_to_fit();
        }
    }).ok();
    WRAP_ROWS.try_with(|c| {
        if let Ok(mut c) = c.try_borrow_mut() {
            c.rest();
        }
    }).ok();
}

pub(super) fn cached_wrap_width(runtime_id: u64, site: u64) -> Option<f32> {
    let key = (runtime_id, site);
    WRAP_WIDTHS.with_borrow(|m| m.get(&key).copied())
}

pub(super) fn update_wrap_width(runtime_id: u64, site: u64, width: f32) -> bool {
    if !width.is_finite() || width <= 0.0 {
        return false;
    }
    let key = (runtime_id, site);
    WRAP_WIDTHS.with_borrow_mut(|m| {
        if let Some(&prev) = m.get(&key)
            && (prev - width).abs() <= 0.5
        {
            return false;
        }
        if m.len() >= MAX_WRAP_WIDTHS && !m.contains_key(&key) {
            m.clear();
        }
        m.insert(key, width);
        true
    })
}

/// Computes the outer gutter width in points for `line_count` lines in `style` without
/// formatting or allocating line-number text.
pub(super) fn gutter_width_for_lines(line_count: usize, style: TextStyle) -> f32 {
    const EIGHTS: &str = "88888888888888888888";
    let digits = digit_count(line_count).max(2);
    let probe = &EIGHTS[..digits.min(EIGHTS.len())];
    let digits_w = rune::text::measure(probe, &[], style, None).0;
    (digits_w + 2.0 * GUTTER_PAD_X).ceil()
}

/// Geometry shared between the line-number gutter and the active-line band behind the editor.
#[derive(Default)]
pub(super) struct GutterPlan {
    pub(super) gutter_width: f32,
    pub(super) gutter_text: String,
    pub(super) active_num_range: Range<usize>,
    pub(super) active_y: f32,
    pub(super) active_h: f32,
}

impl GutterPlan {
    /// Computes gutter text (when `format_numbers` is true), digit width, soft-wrap continuation
    /// lines, and active-line bounds in a single pass.
    pub(super) fn build(
        display_text: &str,
        line_count: usize,
        style: TextStyle,
        active_line: usize,
        wrap_width: Option<f32>,
        format_numbers: bool,
    ) -> GutterPlan {
        let line_count = line_count.max(1);
        let active_line = active_line.min(line_count - 1);
        let line_px = style.line_px();

        let visual_rows = wrap_width
            .filter(|&w| w > 0.0 && w.is_finite())
            .map(|w| visual_rows_per_logical_line(display_text, line_count, style, w));

        if !format_numbers {
            let (active_y, active_h) = match visual_rows.as_deref() {
                Some(rows) => {
                    let before: usize = rows[..active_line].iter().sum();
                    (before as f32 * line_px, rows[active_line] as f32 * line_px)
                }
                None => (active_line as f32 * line_px, line_px),
            };
            return GutterPlan {
                gutter_width: 0.0,
                gutter_text: String::new(),
                active_num_range: 0..0,
                active_y,
                active_h,
            };
        }

        let digits = digit_count(line_count).max(2);
        let gutter_width = gutter_width_for_lines(line_count, style);
        let mut gutter_text = String::with_capacity(line_count * (digits + 1));
        let mut active_num_range = 0..0;
        let mut visual_row = 0usize;
        let mut active_y = 0.0f32;
        let mut active_h = line_px;

        for i in 0..line_count {
            let rows = visual_rows.as_deref().map_or(1, |v| v[i]);
            if i == active_line {
                active_y = visual_row as f32 * line_px;
                active_h = rows as f32 * line_px;
            }
            let num_start = gutter_text.len();
            write!(&mut gutter_text, "{}", i + 1).ok();
            let num_end = gutter_text.len();
            if i == active_line {
                active_num_range = num_start..num_end;
            }
            for _ in 1..rows {
                gutter_text.push('\n');
            }
            if i + 1 < line_count {
                gutter_text.push('\n');
            }
            visual_row += rows;
        }

        GutterPlan {
            gutter_width,
            gutter_text,
            active_num_range,
            active_y,
            active_h,
        }
    }
}

/// Counts visual lines per logical line at `wrap_width` points using Parley's own line breaker,
/// cached by content, style, and quantized width.
pub(super) fn visual_rows_per_logical_line(
    display_text: &str,
    line_count: usize,
    style: TextStyle,
    wrap_width: f32,
) -> Rc<[usize]> {
    if display_text.is_empty() {
        return Rc::from([1]);
    }
    let width_q = (wrap_width * 2.0).round() as u32;
    let key = hash_of((style, width_q, display_text));
    if let Some(hit) = WRAP_ROWS.with_borrow_mut(|c| {
        c.get(&key).filter(|e| e.src == display_text).map(|e| e.rows.clone())
    }) {
        return hit;
    }

    let lines = rune::text::measure_lines(display_text, style, Some(wrap_width));
    let mut counts = vec![0usize; line_count];
    if !lines.is_empty() {
        let bytes = display_text.as_bytes();
        // Walk forward once in O(len) instead of rescanning from byte 0 per visual line.
        let mut cursor = 0usize;
        let mut logical = 0usize;
        for (range, _) in lines {
            let start = range.start.min(bytes.len());
            while cursor < start {
                if bytes[cursor] == b'\n' {
                    logical += 1;
                }
                cursor += 1;
            }
            if let Some(slot) = counts.get_mut(logical) {
                *slot += 1;
            }
        }
    }
    for c in &mut counts {
        if *c == 0 {
            *c = 1;
        }
    }
    let rows: Rc<[usize]> = counts.into();
    let bytes = display_text.len() + rows.len() * size_of::<usize>() + 64;
    WRAP_ROWS.with_borrow_mut(|c| {
        c.insert(key, WrapRowsEntry { src: display_text.to_owned(), rows: rows.clone() }, bytes);
    });
    rows
}

fn digit_count(n: usize) -> usize {
    if n < 10 { 1 } else { (n.ilog10() as usize) + 1 }
}

/// Builds the non-interactive line-number gutter column aligned row-for-row with the code pane.
pub(super) fn build_gutter(
    k: &Kit,
    plan: &GutterPlan,
    style: TextStyle,
    pad_y: f32,
    min_inner_h: f32,
    active_bg: Option<Color>,
) -> El {
    let mut numbers = text(plan.gutter_text.clone())
        .key("gutter-numbers")
        .font(style)
        .align(Align::End)
        .color(k.c.text_faint)
        .w_full();
    if active_bg.is_some() && plan.active_num_range.start < plan.active_num_range.end {
        numbers = numbers.spans(vec![
            Span::new(plan.active_num_range.start, plan.active_num_range.end).color(k.c.text_base),
        ]);
    }

    let mut gutter = col()
        .key("gutter")
        .w(plan.gutter_width)
        .min_w(plan.gutter_width)
        .min_h(min_inner_h + 2.0 * pad_y)
        .py(pad_y)
        .px(GUTTER_PAD_X)
        .fill(k.c.layer_01)
        .border_sides([0.0, 1.0, 0.0, 0.0], k.c.border_muted)
        .a11y_hidden();

    if let Some(bg) = active_bg {
        gutter = gutter.child(
            el().key("gutter-active-line")
                .pin(Some(0.0), Some(pad_y + plan.active_y), Some(0.0), None)
                .h(plan.active_h)
                .fill(bg)
                .motion(Spring::NONE)
                .motion_intent(MotionIntent::STEP),
        );
    }

    gutter.child(numbers)
}
