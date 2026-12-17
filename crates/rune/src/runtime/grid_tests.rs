use std::rc::Rc;

use crate::{Color, Cx, El, Env, GridRow, Runtime, Span, TextStyle, col, grid};

struct Screen {
    rows: Vec<Rc<GridRow>>,
}

fn view(s: &Screen, _: &mut Cx<Screen>) -> El {
    col().w_full().h_full().child(grid(24, 8.0, 18.0, s.rows.clone()).w(192.0).h(18.0 * s.rows.len() as f32))
}

fn row(text: &str, k: usize) -> Rc<GridRow> {
    let style = TextStyle::new(14.0, 400.0).lh(18.0);
    let red = Color { r: 0.8, g: 0.1, b: 0.1, a: 1.0 };
    Rc::new(
        GridRow::new(text, vec![Span::new(0, text.len().min(4)).color(red)], style)
            .fill(0, 3 + k as u16, Color { r: 0.1, g: 0.2, b: 0.3, a: 1.0 })
            .cell(20, 2, "日", style, Color::WHITE),
    )
}

fn instances(rt: &Runtime<Screen>) -> Vec<String> {
    rt.instances.iter().map(|i| format!("{:?}", (i.rect, i.fill, i.params, i.uv, i.clip))).collect()
}

/// Where and how each instance draws, not where its mask sits in the atlas: two runtimes fill
/// their atlases in different orders.
fn placed(rt: &Runtime<Screen>) -> Vec<String> {
    rt.instances.iter().map(|i| format!("{:?}", (i.rect, i.fill, i.params[1], i.clip))).collect()
}

#[test]
fn an_unchanged_screen_draws_what_it_drew() {
    let rows: Vec<_> = (0..6).map(|k| row(&format!("line {k} of output"), k)).collect();
    let mut rt = Runtime::new(Screen { rows }, view, (240.0, 140.0), Env::new(true, 1.5));
    rt.frame(0.0);
    let first = instances(&rt);
    assert!(first.len() > 6 * 4, "fills, glyphs and the wide cell of each row");
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(instances(&rt), first, "rows drawn again from what they drew");
}

#[test]
fn one_changed_row_draws_as_a_fresh_screen_would() {
    let rows: Vec<_> = (0..6).map(|k| row(&format!("line {k} of output"), k)).collect();
    let mut rt = Runtime::new(Screen { rows }, view, (240.0, 140.0), Env::new(true, 1.5));
    rt.frame(0.0);
    rt.update(|s, _| s.rows[2] = row("a new third line", 9));
    rt.frame(1.0 / 60.0);
    let fresh_rows: Vec<_> = (0..6).map(|k| if k == 2 { row("a new third line", 9) } else { row(&format!("line {k} of output"), k) }).collect();
    let mut fresh = Runtime::new(Screen { rows: fresh_rows }, view, (240.0, 140.0), Env::new(true, 1.5));
    fresh.frame(0.0);
    assert_eq!(placed(&rt), placed(&fresh));
}

#[test]
fn zero_size_grid_cells_emit_no_row_fill_rects() {
    fn view((cw, ch): &(f32, f32), _: &mut Cx<(f32, f32)>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(18.0);
        let fill = Color { r: 0.2, g: 0.8, b: 0.4, a: 1.0 };
        let r = Rc::new(GridRow::new("", vec![], style).fill(0, 4, fill));
        col().w_full().h_full().child(grid(24, *cw, *ch, vec![r]).w(192.0).h(18.0))
    }

    for (cw, ch) in [(0.0, 18.0), (8.0, 0.0), (0.0, 0.0), (-8.0, 18.0), (8.0, -18.0)] {
        let mut rt = Runtime::new((cw, ch), view, (240.0, 40.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let rect_count = rt.instances.iter().filter(|i| i.params[1] == crate::render::KIND_RECT).count();
        assert_eq!(rect_count, 0, "zero/negative cell ({cw}, {ch}) emitted fill rects: {:?}", rt.instances);
    }
}

#[test]
fn laid_row_reuses_cached_layout_when_text_epoch_is_unchanged() {
    let retained = row("cached line", 0);
    let mut rt = Runtime::new(Screen { rows: vec![retained.clone()] }, view, (240.0, 60.0), Env::new(true, 1.0));
    let epoch_init = rt.text.text_epoch();
    rt.frame(0.0);
    if retained.laid.borrow().is_none() {
        assert_ne!(rt.text.text_epoch(), epoch_init, "un-cached LaidRow only occurs on a mid-row text_epoch bump");
        assert!(retained.drawn.borrow().is_none(), "mid-row text_epoch bump must also skip caching DrawnRow");
    }
    // Settle any frame-0 synchronous fallback load triggered mid-row by the pinned `"日"` cell.
    rt.frame(1.0 / 60.0);

    let epoch0 = rt.text.text_epoch();
    let (line0, cell0) = {
        let laid = retained.laid.borrow();
        let laid = laid.as_ref().expect("row laid out on first paint");
        assert_eq!(laid.epoch, epoch0);
        (laid.line.clone(), laid.cells[0].clone())
    };

    // Force `DrawnRow` to miss so `paint_grid` enters `laid_row` without advancing `text_epoch()`.
    *retained.drawn.borrow_mut() = None;
    rt.invalidate();
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.text.text_epoch(), epoch0);
    assert_eq!(rt.stats.shaped, 0, "laid_row must hit cache when text_epoch is unchanged");
    let laid = retained.laid.borrow();
    let laid = laid.as_ref().expect("cached LaidRow kept");
    assert_eq!(laid.epoch, epoch0);
    assert!(Rc::ptr_eq(&laid.line, &line0), "line layout must be reused at same text_epoch");
    assert!(Rc::ptr_eq(&laid.cells[0], &cell0), "pinned cell layout must be reused at same text_epoch");
}

#[test]
fn laid_row_invalidates_and_drops_stale_layout_on_text_epoch_bump() {
    let retained = row("stale fallback row", 1);
    let mut rt = Runtime::new(Screen { rows: vec![retained.clone()] }, view, (240.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let epoch0 = rt.text.text_epoch();
    let (weak_line, weak_cell) = {
        let laid = retained.laid.borrow();
        let laid = laid.as_ref().expect("row laid out on first paint");
        assert_eq!(laid.epoch, epoch0);
        (Rc::downgrade(&laid.line), Rc::downgrade(&laid.cells[0]))
    };

    // Trigger `TextSystem::drop_shaped()` on this runtime (same `text_epoch()` bump path as async
    // font arrival via `follow_async_fallbacks` / `follow_full_faces`) without rebuilding `GridRow`
    // or manually clearing `row.laid` / `row.drawn`.
    let ja = crate::text::Language::parse("ja").ok();
    assert!(rt.core_mut().text.set_language(ja));
    let epoch1 = rt.text.text_epoch();
    assert_ne!(epoch1, epoch0, "set_language must advance text_epoch via drop_shaped");
    assert_eq!(weak_line.strong_count(), 1, "only the stale LaidRow still holds the old line Rc");
    assert_eq!(weak_cell.strong_count(), 1, "only the stale LaidRow still holds the old cell Rc");

    rt.frame(1.0 / 60.0);

    let epoch_after = rt.text.text_epoch();
    assert!(epoch_after >= epoch1);
    assert!(rt.stats.shaped > 0, "laid_row must re-shape after text_epoch advances");
    assert!(weak_line.upgrade().is_none(), "stale line layout must be dropped on epoch mismatch");
    assert!(weak_cell.upgrade().is_none(), "stale cell layout must be dropped on epoch mismatch");

    let (line1, cell1) = {
        let laid = retained.laid.borrow();
        let laid = laid.as_ref().expect("row re-laid after text_epoch bump");
        assert_eq!(laid.epoch, epoch_after);
        (laid.line.clone(), laid.cells[0].clone())
    };

    // Subsequent `DrawnRow` miss at the new epoch hits the updated `LaidRow` cache again.
    *retained.drawn.borrow_mut() = None;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.shaped, 0, "laid_row must hit cache again once refreshed to new text_epoch");
    let laid = retained.laid.borrow();
    let laid = laid.as_ref().expect("refreshed LaidRow kept");
    assert_eq!(laid.epoch, epoch_after);
    assert!(Rc::ptr_eq(&laid.line, &line1));
    assert!(Rc::ptr_eq(&laid.cells[0], &cell1));
}

#[test]
fn laid_row_repaints_fresh_glyphs_after_font_change_without_rebuilding_row() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);

    let style = TextStyle::new(14.0, 400.0).lh(18.0);
    let retained = Rc::new(GridRow::new("iiiWWW iiiWWW", vec![], style));
    let mut rt = Runtime::new(Screen { rows: vec![retained.clone()] }, view, (240.0, 60.0), Env::new(true, 1.0));
    let (orig_sans, orig_mono) = {
        let (s, m) = rt.text.families();
        (s.to_owned(), m.to_owned())
    };
    let _guard = crate::text::with_families(&orig_sans, &orig_mono);

    rt.frame(0.0);
    let epoch0 = rt.text.text_epoch();
    let weak_line = Rc::downgrade(&retained.laid.borrow().as_ref().expect("initial laid row").line);

    let next_sans = if orig_sans == "monospace" { "sans-serif" } else { "monospace" };
    assert!(rt.core_mut().text.set_families(next_sans, &orig_mono));
    assert_ne!(rt.text.text_epoch(), epoch0);

    rt.frame(1.0 / 60.0);
    assert!(weak_line.upgrade().is_none(), "font family change must replace cached LaidRow");
    assert_eq!(retained.laid.borrow().as_ref().expect("re-laid row").epoch, rt.text.text_epoch());

    let fresh_row = Rc::new(GridRow::new("iiiWWW iiiWWW", vec![], style));
    let mut fresh = Runtime::new(Screen { rows: vec![fresh_row] }, view, (240.0, 60.0), Env::new(true, 1.0));
    assert!(fresh.core_mut().text.set_families(next_sans, &orig_mono));
    fresh.frame(0.0);
    assert_eq!(placed(&rt), placed(&fresh), "re-painted retained GridRow must match fresh row in new font");
}

/// Full geometry signature independent of atlas mask placement (includes segment endpoints and
/// triangle vertices stored in `radii` / `uv`, plus `clip` and `fade`).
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

fn rich_row(text: &str, k: usize) -> Rc<GridRow> {
    let style = TextStyle::new(14.0, 400.0).lh(18.0);
    let red = Color { r: 0.85, g: 0.15, b: 0.15, a: 1.0 };
    let cyan = Color { r: 0.1, g: 0.75, b: 0.85, a: 1.0 };
    let bg = Color { r: 0.2, g: 0.25, b: 0.35, a: 1.0 };
    let ul = Color { r: 0.9, g: 0.7, b: 0.2, a: 1.0 };
    let mut spans = vec![Span::new(0, text.len().min(4)).color(red)];
    if text.len() > 8 {
        spans.push(Span::new(5, 8).color(cyan).bg(bg, 1.0).underline(ul));
    }
    let over = crate::Shape::new()
        .stroke([[2.0, 15.0], [18.0, 13.0], [34.0, 15.0]], 1.0, ul)
        .rect([40.0, 1.0, 6.0, 16.0], bg)
        .fill([[50.0, 14.0], [56.0, 4.0], [62.0, 14.0]], cyan);
    Rc::new(
        GridRow::new(text, spans, style)
            .fill(0, 3 + (k as u16 % 5), Color { r: 0.12, g: 0.18, b: 0.28, a: 1.0 })
            .cell(20, 2, "日", style, Color::WHITE)
            .shape(over),
    )
}

#[test]
fn drawn_row_hits_cache_across_integer_vertical_scroll_and_matches_fresh_paint() {
    struct ScrollScreen {
        rows: Vec<Rc<GridRow>>,
        y_off: f32,
        clip_size: (f32, f32),
        snap: bool,
    }
    fn scroll_view(s: &ScrollScreen, _: &mut Cx<ScrollScreen>) -> El {
        let g = grid(24, 8.0, 18.0, s.rows.clone())
            .w(192.0)
            .h(18.0 * s.rows.len() as f32)
            .offset(0.0, s.y_off)
            .offset_motion(crate::Spring::NONE)
            .pixel_snap(s.snap);
        col().w_full().h_full().child(col().size(s.clip_size.0, s.clip_size.1).clip_soft(0.0).child(g))
    }

    for &scale in &[1.0f32, 1.5, 2.0] {
        let make_rows = || -> Vec<Rc<GridRow>> {
            (0..6)
                .map(|k| {
                    let text = if k == 2 {
                        format!("line {k} overflowing terminal row text past twenty four columns!!")
                    } else {
                        format!("line {k} of smooth scrolled output")
                    };
                    rich_row(&text, k)
                })
                .collect()
        };
        let rows = make_rows();
        let mut rt = Runtime::new(
            ScrollScreen { rows: rows.clone(), y_off: 18.0, clip_size: (220.0, 220.0), snap: true },
            scroll_view,
            (260.0, 260.0),
            Env::new(true, scale),
        );
        rt.frame(0.0);
        // Settle any synchronous fallback font load on frame 0 before recording initial cache state.
        rt.invalidate();
        rt.frame(1.0 / 60.0);

        let initial_y: Vec<f32> = rows.iter().map(|r| r.drawn.borrow().as_ref().expect("cached DrawnRow").y).collect();
        let initial_hits: Vec<u32> = rows.iter().map(|r| r.drawn.borrow().as_ref().unwrap().hits.get()).collect();

        // 1. Ctrl-E style 1-line scroll: drop top row, shift rows 1..6 up by 1 cell, append new row.
        let new_tail = rich_row("line 6 appended at bottom", 6);
        rt.update(|s, _| {
            s.rows.remove(0);
            s.rows.push(new_tail.clone());
        });
        rt.frame(2.0 / 60.0);

        for (idx, r) in rows[1..].iter().enumerate() {
            let d = r.drawn.borrow();
            let d = d.as_ref().expect("retained row keeps DrawnRow");
            assert_eq!(d.y, initial_y[idx + 1], "scale={scale} row {}: cache must stay at original y", idx + 1);
            assert!(d.hits.get() > initial_hits[idx + 1], "scale={scale} row {}: Ctrl-E must hit DrawnRow cache", idx + 1);
        }
        let mut expected_rows = make_rows();
        expected_rows.remove(0);
        expected_rows.push(rich_row("line 6 appended at bottom", 6));
        let mut fresh = Runtime::new(
            ScrollScreen { rows: expected_rows, y_off: 18.0, clip_size: (220.0, 220.0), snap: true },
            scroll_view,
            (260.0, 260.0),
            Env::new(true, scale),
        );
        fresh.frame(0.0);
        assert_eq!(placed_full(&rt), placed_full(&fresh), "scale={scale}: Ctrl-E shifted DrawnRow must match fresh paint");

        // 2. Smooth vertical scroll across exact integer device-pixel steps (e.g. 2/scale pt = 2 px).
        let step_pt = 4.0 / scale;
        for step in 1..=5 {
            let next_y = 18.0 + step as f32 * step_pt;
            let prev_hits: Vec<u32> = rows[1..].iter().map(|r| r.drawn.borrow().as_ref().unwrap().hits.get()).collect();
            rt.update(|s, _| s.y_off = next_y);
            rt.invalidate();
            rt.frame((2 + step) as f64 / 60.0);
            assert_eq!(rt.stats.shaped, 0, "scale={scale} step={step}: scroll must not re-shape");
            for (idx, r) in rows[1..].iter().enumerate() {
                let d = r.drawn.borrow();
                let d = d.as_ref().unwrap();
                assert_eq!(d.hits.get(), prev_hits[idx] + 1, "scale={scale} step={step} row {idx}: must hit DrawnRow");
            }
            let mut f_rows = make_rows();
            f_rows.remove(0);
            f_rows.push(rich_row("line 6 appended at bottom", 6));
            let mut fresh = Runtime::new(
                ScrollScreen { rows: f_rows, y_off: next_y, clip_size: (220.0, 220.0), snap: true },
                scroll_view,
                (260.0, 260.0),
                Env::new(true, scale),
            );
            fresh.frame(0.0);
            assert_eq!(placed_full(&rt), placed_full(&fresh), "scale={scale} step={step}: smooth scroll must match fresh paint");
        }
    }
}

#[test]
fn drawn_row_invalidates_on_subpixel_phase_scale_clip_and_text_epoch() {
    struct State {
        rows: Vec<Rc<GridRow>>,
        y_off: f32,
        clip_w: f32,
        clip_h: f32,
        snap: bool,
        ch: f32,
    }
    fn v(s: &State, _: &mut Cx<State>) -> El {
        let g = grid(24, 8.0, s.ch, s.rows.clone())
            .w(192.0)
            .h(s.ch * s.rows.len() as f32)
            .offset(0.0, s.y_off)
            .offset_motion(crate::Spring::NONE)
            .pixel_snap(s.snap);
        col().w_full().h_full().child(col().size(s.clip_w, s.clip_h).motion(crate::Spring::NONE).clip_soft(0.0).child(g))
    }

    let make = || rich_row("subpixel & clip test row", 1);
    let r = make();
    let mut rt = Runtime::new(
        State { rows: vec![r.clone()], y_off: 10.0, clip_w: 220.0, clip_h: 120.0, snap: false, ch: 18.0 },
        v,
        (260.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(r.drawn.borrow().as_ref().unwrap().y, 10.0);

    // 1. Subpixel phase shift (10.0 -> 10.5): must miss DrawnRow and re-emit accurately.
    rt.update(|s, _| s.y_off = 10.5);
    rt.invalidate();
    rt.frame(2.0 / 60.0);
    {
        let d = r.drawn.borrow();
        let d = d.as_ref().unwrap();
        assert_eq!(d.y, 10.5, "subpixel phase change must repaint and update cached y");
        assert_eq!(d.hits.get(), 0, "subpixel phase change must miss DrawnRow");
    }
    let mut fresh = Runtime::new(
        State { rows: vec![make()], y_off: 10.5, clip_w: 220.0, clip_h: 120.0, snap: false, ch: 18.0 },
        v,
        (260.0, 160.0),
        Env::new(true, 1.0),
    );
    fresh.frame(0.0);
    assert_eq!(placed_full(&rt), placed_full(&fresh), "fractional y phase must match fresh paint");

    // 2. Integer delta at SAME binary-exact subpixel phase (10.5 -> 28.5, dy = +18.0): must HIT!
    rt.update(|s, _| s.y_off = 28.5);
    rt.invalidate();
    rt.frame(3.0 / 60.0);
    {
        let d = r.drawn.borrow();
        let d = d.as_ref().unwrap();
        assert_eq!(d.y, 10.5);
        assert_eq!(d.hits.get(), 1, "integer shift keeping subpixel phase must hit DrawnRow");
    }
    let mut fresh = Runtime::new(
        State { rows: vec![make()], y_off: 28.5, clip_w: 220.0, clip_h: 120.0, snap: false, ch: 18.0 },
        v,
        (260.0, 160.0),
        Env::new(true, 1.0),
    );
    fresh.frame(0.0);
    assert_eq!(placed_full(&rt), placed_full(&fresh), "same-phase integer shift must match fresh paint");

    // 3. Horizontal clip change (220 -> 64): must miss DrawnRow and re-emit accurately.
    rt.update(|s, _| s.clip_w = 64.0);
    rt.invalidate();
    rt.frame(4.0 / 60.0);
    assert_eq!(r.drawn.borrow().as_ref().unwrap().hits.get(), 0, "horizontal clip change must invalidate DrawnRow");
    let mut fresh = Runtime::new(
        State { rows: vec![make()], y_off: 28.5, clip_w: 64.0, clip_h: 120.0, snap: false, ch: 18.0 },
        v,
        (260.0, 160.0),
        Env::new(true, 1.0),
    );
    fresh.frame(0.0);
    assert_eq!(placed_full(&rt), placed_full(&fresh), "horizontal clip invalidation must match fresh paint");

    // 4. Vertical clip narrowing to partially clip cached row: replay hits cache and culls glyphs identically.
    rt.update(|s, _| {
        s.y_off = 0.0;
        s.clip_w = 220.0;
        s.clip_h = 120.0;
        s.snap = true;
    });
    rt.invalidate();
    rt.frame(5.0 / 60.0);
    let hits_before_vclip = r.drawn.borrow().as_ref().unwrap().hits.get();
    rt.update(|s, _| s.clip_h = 8.0);
    rt.invalidate();
    rt.frame(6.0 / 60.0);
    assert_eq!(r.drawn.borrow().as_ref().unwrap().hits.get(), hits_before_vclip + 1, "vertical clip change must still replay cached DrawnRow");
    let mut fresh = Runtime::new(
        State { rows: vec![make()], y_off: 0.0, clip_w: 220.0, clip_h: 8.0, snap: true, ch: 18.0 },
        v,
        (260.0, 160.0),
        Env::new(true, 1.0),
    );
    fresh.frame(0.0);
    assert_eq!(placed_full(&rt), placed_full(&fresh), "vertical clip narrowing must match fresh paint");

    // 5. Scale change (1.0 -> 2.0): must invalidate both LaidRow and DrawnRow.
    rt.core_mut().env = Env::new(true, 2.0);
    rt.update(|s, _| s.clip_h = 120.0);
    rt.invalidate();
    rt.frame(7.0 / 60.0);
    assert_eq!(r.drawn.borrow().as_ref().unwrap().hits.get(), 0, "scale change must invalidate DrawnRow");
    let mut fresh = Runtime::new(
        State { rows: vec![make()], y_off: 0.0, clip_w: 220.0, clip_h: 120.0, snap: true, ch: 18.0 },
        v,
        (260.0, 160.0),
        Env::new(true, 2.0),
    );
    fresh.frame(0.0);
    assert_eq!(placed_full(&rt), placed_full(&fresh), "scale change must match fresh paint");

    // 6. text_epoch() advance: must invalidate DrawnRow and LaidRow without rebuilding GridRow.
    let ja = crate::text::Language::parse("ja").ok();
    assert!(rt.core_mut().text.set_language(ja));
    rt.invalidate();
    rt.frame(8.0 / 60.0);
    if let Some(d) = r.drawn.borrow().as_ref() {
        assert_eq!(d.hits.get(), 0, "text_epoch bump must invalidate DrawnRow");
    } else {
        // Mid-row synchronous fallback load bumped text_epoch again (#4099 skip); settle on next frame.
        rt.frame(9.0 / 60.0);
        assert_eq!(r.drawn.borrow().as_ref().unwrap().hits.get(), 0, "settled DrawnRow must start fresh");
    }
    assert_eq!(r.laid.borrow().as_ref().unwrap().epoch, rt.text.text_epoch());

    // 7. Fractional DPI alternating snapped row height (scale=1.5, ch=15.0 => 22.5 px alternating 22/23).
    let alt = make();
    let filler = make();
    let mut rt_alt = Runtime::new(
        State { rows: vec![alt.clone(), filler], y_off: 0.0, clip_w: 220.0, clip_h: 120.0, snap: true, ch: 15.0 },
        v,
        (260.0, 160.0),
        Env::new(true, 1.5),
    );
    rt_alt.frame(0.0);
    rt_alt.frame(1.0 / 60.0);
    rt_alt.update(|s, _| s.rows.swap(0, 1));
    rt_alt.invalidate();
    rt_alt.frame(2.0 / 60.0);
    assert_eq!(alt.drawn.borrow().as_ref().unwrap().hits.get(), 0, "snapped row height change (23 <-> 22 px) must miss DrawnRow");
    let mut fresh_alt = Runtime::new(
        State { rows: vec![make(), make()], y_off: 0.0, clip_w: 220.0, clip_h: 120.0, snap: true, ch: 15.0 },
        v,
        (260.0, 160.0),
        Env::new(true, 1.5),
    );
    fresh_alt.frame(0.0);
    assert_eq!(placed_full(&rt_alt), placed_full(&fresh_alt), "alternating snapped row height must match fresh paint");

    // 8. Partially clipped initial paint must not retain a truncated DrawnRow when expanded.
    let edge_row = Rc::new(GridRow::new("abc_xyz___", vec![], TextStyle::new(14.0, 400.0).lh(18.0)));
    let mut rt_edge = Runtime::new(
        State { rows: vec![edge_row.clone()], y_off: 0.0, clip_w: 220.0, clip_h: 6.0, snap: true, ch: 18.0 },
        v,
        (260.0, 160.0),
        Env::new(true, 1.0),
    );
    rt_edge.set_system_reduced_motion(true);
    rt_edge.frame(0.0);
    assert!(edge_row.drawn.borrow().is_none(), "vertically truncated row must skip caching DrawnRow");
    rt_edge.update(|s, _| s.clip_h = 60.0);
    rt_edge.invalidate();
    rt_edge.frame(1.0 / 60.0);
    let mut fresh_edge = Runtime::new(
        State { rows: vec![Rc::new(GridRow::new("abc_xyz___", vec![], TextStyle::new(14.0, 400.0).lh(18.0)))], y_off: 0.0, clip_w: 220.0, clip_h: 60.0, snap: true, ch: 18.0 },
        v,
        (260.0, 160.0),
        Env::new(true, 1.0),
    );
    fresh_edge.frame(0.0);
    assert_eq!(placed_full(&rt_edge), placed_full(&fresh_edge), "row expanded from clipped entry must emit every glyph");
}

#[test]
fn grid_row_owned_layout_does_not_churn_shared_text_cache_or_layout_ids() {
    let rows: Vec<_> = (0..10).map(|k| row(&format!("ephemeral terminal row #{k}"), k)).collect();
    let mut rt = Runtime::new(Screen { rows: rows.clone() }, view, (240.0, 220.0), Env::new(true, 1.0));
    let before = rt.text.cached_layout_count();
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.text.cached_layout_count(), before, "GridRow must use Keep::Owned and not populate TextSystem::layouts");
    for r in &rows {
        let laid = r.laid.borrow();
        let laid = laid.as_ref().expect("GridRow caches its own LaidRow");
        assert!(rt.text.layout_id(&laid.line).is_none(), "GridRow must not churn LayoutIds");
    }
}

#[test]
fn grid_row_byte_order_bypasses_bidi_while_default_matches_rich_ltr() {
    fn rich_view(&(sample, style, bo): &(&'static str, TextStyle, bool), _: &mut Cx<(&'static str, TextStyle, bool)>) -> El {
        let mut e = crate::rich(sample, vec![]).font(style).truncate_fade_width(0.0).w(192.0).h(18.0);
        if bo {
            e = e.text_byte_order(true);
        }
        col().w_full().h_full().child(e)
    }

    let style = TextStyle::new(14.0, 400.0).lh(18.0);
    let sample = "ab\u{202E}cd\u{202C}ef";
    let default_row = Rc::new(GridRow::new(sample, vec![], style));
    let mut rt_def = Runtime::new(Screen { rows: vec![default_row] }, view, (240.0, 40.0), Env::new(true, 1.0));
    rt_def.frame(0.0);

    let mut rt_rich = Runtime::new((sample, style, false), rich_view, (240.0, 40.0), Env::new(true, 1.0));
    rt_rich.frame(0.0);
    assert_eq!(placed_full(&rt_def), placed_full(&rt_rich), "default GridRow must stay pixel-exact with LTR El::rich");

    let bo_row = Rc::new(GridRow::new(sample, vec![], style).byte_order(true));
    let mut rt_bo = Runtime::new(Screen { rows: vec![bo_row] }, view, (240.0, 40.0), Env::new(true, 1.0));
    rt_bo.frame(0.0);

    let mut rt_rich_bo = Runtime::new((sample, style, true), rich_view, (240.0, 40.0), Env::new(true, 1.0));
    rt_rich_bo.frame(0.0);
    assert_eq!(placed_full(&rt_bo), placed_full(&rt_rich_bo), "byte_order(true) GridRow must match El::text_byte_order(true)");
    assert_ne!(placed_full(&rt_bo), placed_full(&rt_def), "byte_order(true) must suppress U+202E reversal");
}

#[test]
fn grid_row_cell_build_allocates_no_per_cell_specs_or_text_cold() {
    let style = TextStyle { family: crate::Family::Named("Menlo"), ..TextStyle::new(14.0, 400.0).lh(18.0) };
    let bold = TextStyle { weight: 700.0, ..style };
    let color = Color { r: 0.9, g: 0.8, b: 0.7, a: 1.0 };
    // Pre-warm the thread-local StyleRef interner and keep both styles live across the measured build.
    let _warm_base = GridRow::new("", Vec::new(), style);
    let _warm_bold = GridRow::new("", Vec::new(), bold);

    let before = crate::tooling::test_alloc::allocs();
    let mut row = GridRow::new("   ", Vec::new(), style);
    for col in 0..170u16 {
        row = row.cell(col, 1, "ש", style, color);
    }
    let used = crate::tooling::test_alloc::allocs() - before;

    assert!(row.line.cold.get().is_none(), "GridRow::new must keep TextSpec::cold unallocated");
    assert_eq!(row.cells.len(), 170);
    for cell in &row.cells {
        assert!(crate::el::StyleRef::ptr_eq(&row.line.style_ref, &cell.style_ref), "pinned cell must reuse row line StyleRef");
    }
    assert!(used <= 8, "building 170 pinned cells must only allocate Vec<GridCell> growths (got {used})");

    // With pre-reserved Vec<GridCell>, 170 alternating bold/base .cell() calls must allocate 0 times
    // and reuse both interned StyleRefs via the 2-cell + base-line fast path.
    let mut alt = GridRow::new("   ", Vec::new(), style);
    alt.cells.reserve(170);
    let before_zero = crate::tooling::test_alloc::allocs();
    for col in 0..170u16 {
        let cell_style = if col % 2 == 0 { bold } else { style };
        alt = alt.cell(col, 1, "ש", cell_style, color);
    }
    let used_zero = crate::tooling::test_alloc::allocs() - before_zero;
    assert_eq!(used_zero, 0, "170 alternating base/bold .cell() calls with pre-reserved Vec must allocate 0 times");
    for (i, cell) in alt.cells.iter().enumerate() {
        let expected = if i % 2 == 0 { &_warm_bold.line.style_ref } else { &alt.line.style_ref };
        assert!(crate::el::StyleRef::ptr_eq(expected, &cell.style_ref));
    }
    drop((_warm_base, _warm_bold));
}

#[test]
fn grid_cell_footprint_and_retained_bytes_account_for_owned_and_dedup_shared_cells() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<crate::el::grid::GridCell>(), 56);
    #[cfg(target_pointer_width = "32")]
    assert_eq!(std::mem::size_of::<crate::el::grid::GridCell>(), 36);

    let style = TextStyle::new(14.0, 400.0).lh(18.0);
    let rc_hdr = 2 * std::mem::size_of::<usize>();
    let make_grid = |row: Rc<GridRow>| crate::el::grid::Grid {
        cols: 80,
        cell: [8.0, 18.0],
        rows: vec![row],
        caret: None,
    };

    // Inline/static line with no cells must not double-count inline TextSpec bytes.
    let bare = Rc::new(GridRow::new("abc", Vec::new(), style));
    let bare_grid = make_grid(bare);
    let expected_bare = std::mem::size_of::<crate::el::grid::Grid>()
        + bare_grid.rows.capacity() * std::mem::size_of::<Rc<GridRow>>()
        + rc_hdr
        + std::mem::size_of::<GridRow>();
    assert_eq!(
        bare_grid.retained_bytes(),
        expected_bare,
        "bare GridRow must not double-count inline TextSpec bytes",
    );

    // Owned >22-byte cell string must be counted in addition to Vec<GridCell> capacity.
    let owned_str = "x".repeat(64);
    let owned_row = Rc::new(GridRow::new("abc", Vec::new(), style).cell(0, 1, owned_str, style, Color::WHITE));
    let owned_cap = owned_row.cells.capacity() * std::mem::size_of::<crate::el::grid::GridCell>();
    let owned_grid = make_grid(owned_row);
    assert_eq!(
        owned_grid.retained_bytes(),
        expected_bare + owned_cap + 64,
        "Owned >22-byte cell string must contribute its exact heap length",
    );

    // Shared Rc<str> cell strings must be deduplicated through `seen` across cells in the grid.
    let shared: Rc<str> = Rc::from("y".repeat(80));
    let shared_one = Rc::new(GridRow::new("abc", Vec::new(), style).cell(0, 1, Rc::clone(&shared), style, Color::WHITE));
    let cap_one = shared_one.cells.capacity() * std::mem::size_of::<crate::el::grid::GridCell>();
    let grid_one = make_grid(shared_one);

    let shared_two = Rc::new(
        GridRow::new("abc", Vec::new(), style)
            .cell(0, 1, Rc::clone(&shared), style, Color::WHITE)
            .cell(2, 1, Rc::clone(&shared), style, Color::WHITE),
    );
    let cap_two = shared_two.cells.capacity() * std::mem::size_of::<crate::el::grid::GridCell>();
    let grid_two = make_grid(shared_two);

    assert_eq!(grid_one.retained_bytes(), expected_bare + cap_one + rc_hdr + 80);
    assert_eq!(
        grid_two.retained_bytes() - cap_two,
        grid_one.retained_bytes() - cap_one,
        "shared Rc<str> cell content must be counted once across cells",
    );
}

/// Rasterizes one `Runtime` frame through Rune's CPU renderer with glyph atlas masks filled,
/// returning the BGRA8 pixel buffer alongside per-glyph geometry and atlas mask texel signatures.
#[allow(clippy::type_complexity)]
fn render_grid_pixels_and_masks<S: 'static>(
    rt: &mut Runtime<S>,
    vp: (f32, f32),
    scale: f32,
) -> (Vec<u8>, Vec<([u32; 4], [u32; 4], [u32; 4], [u32; 4], bool, u32, Vec<u8>)>) {
    use crate::render::cpu_boot::{self, CpuPainter, Scene, Target};
    cpu_boot::attach_text(&mut rt.core_mut().text.atlas);
    rt.frame(0.0);
    let _ = cpu_boot::fill_masks(&mut rt.core_mut().text.atlas, 1);
    let (dw, dh) = ((vp.0 * scale).round() as u32, (vp.1 * scale).round() as u32);
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (dw, dh), rt.clear_color());
    assert_eq!(scene.needs_gpu(), None, "grid/El text scene must be CPU-paintable");
    let mut buf = vec![0u8; (dw * dh * 4) as usize];
    let mut painter = CpuPainter::new(1);
    painter.paint(&scene, &mut Target::new(&mut buf, dw, dh)).expect("CPU paint succeeds");

    let stride = crate::text::ATLAS_SIZE as usize;
    let mut masks = Vec::new();
    for inst in &rt.instances {
        if inst.params[1] != crate::render::KIND_GLYPH || inst.radii[3] > 0.0 {
            continue;
        }
        let page = inst.params[2].round() as usize;
        let ux = inst.uv[0].round() as usize;
        let uy = inst.uv[1].round() as usize;
        let is_lcd = inst.radii[0] > 0.5;
        let w = inst.rect[2].round() as usize * if is_lcd { 3 } else { 1 };
        let h = inst.rect[3].round() as usize;
        let data: std::borrow::Cow<'_, [u8]> = match rt.text.atlas.page_data(page) {
            Some(p) if !p.is_empty() => std::borrow::Cow::Borrowed(p),
            _ if rt.text.atlas.has_sparse_masks(page) => std::borrow::Cow::Owned(rt.text.atlas.read_page_alpha(page)),
            _ => std::borrow::Cow::Borrowed(&[][..]),
        };
        let mut texels = Vec::with_capacity(w * h);
        if w > 0 && h > 0 {
            for row in 0..h {
                let start = (uy + row) * stride + ux;
                texels.extend_from_slice(&data[start..start + w]);
            }
        }
        masks.push((
            inst.rect.map(f32::to_bits),
            inst.fill.map(f32::to_bits),
            inst.clip.map(f32::to_bits),
            inst.fade,
            is_lcd,
            inst.params[3].to_bits(),
            texels,
        ));
    }
    (buf, masks)
}

#[test]
fn grid_row_pinned_cells_match_el_in_ltr_and_rtl_and_byte_order_is_order_independent() {
    let style = TextStyle::new(14.0, 400.0).lh(18.0);
    let accent = TextStyle::new(14.0, 700.0).lh(18.0);
    let line_text = "ab  cd  ef";
    let cells: [(u16, u16, &'static str, TextStyle, Color); 5] = [
        (2, 1, "Q", style, Color { r: 0.9, g: 0.3, b: 0.2, a: 1.0 }),
        (5, 2, "漢", style, Color { r: 0.2, g: 0.8, b: 0.4, a: 1.0 }),
        (9, 1, "e\u{0301}", accent, Color { r: 0.3, g: 0.5, b: 0.95, a: 1.0 }),
        (12, 2, "אב", style, Color { r: 0.95, g: 0.85, b: 0.25, a: 1.0 }),
        (16, 2, "aא", accent, Color { r: 0.8, g: 0.4, b: 0.95, a: 1.0 }),
    ];

    let build_row = |bo: bool, bo_first: bool| -> Rc<GridRow> {
        let mut row = GridRow::new(line_text, Vec::new(), style);
        if bo && bo_first {
            row = row.byte_order(true);
        }
        for &(c, w, txt, st, col_c) in &cells {
            row = row.cell(c, w, txt, st, col_c);
        }
        if bo && !bo_first {
            row = row.byte_order(true);
        }
        Rc::new(row)
    };

    fn grid_view((dir, row): &(crate::Direction, Rc<GridRow>), _: &mut Cx<(crate::Direction, Rc<GridRow>)>) -> El {
        col().w(192.0).h(18.0).dir(*dir).child(grid(24, 8.0, 18.0, vec![row.clone()]).w(192.0).h(18.0))
    }

    struct ElRef {
        dir: crate::Direction,
        bo: bool,
        line_text: &'static str,
        style: TextStyle,
        cells: [(u16, u16, &'static str, TextStyle, Color); 5],
    }

    fn el_view(s: &ElRef, _: &mut Cx<ElRef>) -> El {
        let mut line = crate::rich(s.line_text, Vec::new()).font(s.style).truncate_fade_width(0.0).w(192.0).h(18.0);
        if s.bo {
            line = line.text_byte_order(true);
        }
        let mut row_box = crate::el().w(192.0).h(18.0).child(line);
        for &(col_idx, _, txt, st, col_c) in &s.cells {
            let mut cell_el = crate::text(txt)
                .font(st)
                .color(col_c)
                .absolute(f32::from(col_idx) * 8.0, 0.0)
                .unmirrored();
            if s.bo {
                cell_el = cell_el.text_byte_order(true);
            } else if s.dir == crate::Direction::Rtl {
                cell_el = cell_el.align(crate::Align::End);
            }
            row_box = row_box.child(cell_el);
        }
        col().w(192.0).h(18.0).dir(s.dir).child(row_box)
    }

    let vp = (240.0, 40.0);
    let mut pixels_by_dir = Vec::new();
    for dir in [crate::Direction::Ltr, crate::Direction::Rtl] {
        for bo in [false, true] {
            let mut rt_grid = Runtime::new((dir, build_row(bo, false)), grid_view, vp, Env::new(true, 1.0));
            let (px_grid, masks_grid) = render_grid_pixels_and_masks(&mut rt_grid, vp, 1.0);

            let mut rt_el = Runtime::new(
                ElRef { dir, bo, line_text, style, cells },
                el_view,
                vp,
                Env::new(true, 1.0),
            );
            let (px_el, masks_el) = render_grid_pixels_and_masks(&mut rt_el, vp, 1.0);

            assert!(!masks_grid.is_empty(), "test row must emit glyph masks (dir={dir:?}, byte_order={bo})");
            assert!(
                px_grid.chunks_exact(4).any(|px| px != &px_grid[px_grid.len() - 4..]),
                "rasterized frame must contain non-background glyph pixels (dir={dir:?}, byte_order={bo})",
            );
            assert_eq!(
                placed_full(&rt_grid),
                placed_full(&rt_el),
                "GridRow pinned cells must match El instance geometry (dir={dir:?}, byte_order={bo})",
            );
            assert_eq!(
                masks_grid,
                masks_el,
                "GridRow pinned cells must match El glyph atlas masks (dir={dir:?}, byte_order={bo})",
            );
            assert_eq!(
                px_grid,
                px_el,
                "GridRow pinned cells must match El rasterized pixels bit-for-bit (dir={dir:?}, byte_order={bo})",
            );
            if !bo {
                pixels_by_dir.push(px_grid);
            }
        }

        // Calling `.byte_order(true)` before or after `.cell(...)` must render identically.
        let mut rt_after = Runtime::new((dir, build_row(true, false)), grid_view, vp, Env::new(true, 1.0));
        let (px_after, masks_after) = render_grid_pixels_and_masks(&mut rt_after, vp, 1.0);
        let mut rt_before = Runtime::new((dir, build_row(true, true)), grid_view, vp, Env::new(true, 1.0));
        let (px_before, masks_before) = render_grid_pixels_and_masks(&mut rt_before, vp, 1.0);
        assert_eq!(
            placed_full(&rt_after),
            placed_full(&rt_before),
            ".cell(...).byte_order(true) must match .byte_order(true).cell(...) geometry (dir={dir:?})",
        );
        assert_eq!(
            masks_after,
            masks_before,
            ".cell(...).byte_order(true) must match .byte_order(true).cell(...) glyph masks (dir={dir:?})",
        );
        assert_eq!(
            px_after,
            px_before,
            ".cell(...).byte_order(true) must match .byte_order(true).cell(...) pixels (dir={dir:?})",
        );
    }
    assert_ne!(
        pixels_by_dir[0],
        pixels_by_dir[1],
        "LTR and RTL container renders with bidi-sensitive cells must produce distinct pixels",
    );
}

#[test]
fn grid_row_reading_line_accounts_for_retained_bytes_without_changing_painted_pixels() {
    let style = TextStyle::new(14.0, 400.0).lh(18.0);
    let make_row = |reading: Option<&str>| {
        let over = crate::Shape::new().stroke([[4.0, 0.0], [4.0, 9.0], [20.0, 9.0]], 1.0, Color::WHITE);
        let row = GridRow::new("    alpha  ", Vec::new(), style)
            .shape(over)
            .cell(9, 2, "漢", style, Color::WHITE);
        Rc::new(match reading {
            Some(text) => row.reading_line(text),
            None => row,
        })
    };
    let make_grid = |row: Rc<GridRow>| crate::el::grid::Grid {
        cols: 24,
        cell: [8.0, 18.0],
        rows: vec![row],
        caret: None,
    };

    let base = make_row(None);
    let empty_override = make_row(Some(""));
    let reading_text = "├── alpha  ";
    let with_reading = make_row(Some(reading_text));

    let base_bytes = make_grid(Rc::clone(&base)).retained_bytes();
    assert_eq!(
        make_grid(Rc::clone(&empty_override)).retained_bytes(),
        base_bytes,
        "empty reading_line(\"\") override must contribute +0 retained bytes",
    );
    assert_eq!(empty_override.reading_line.as_deref(), Some(""));
    assert_eq!(
        make_grid(Rc::clone(&with_reading)).retained_bytes(),
        base_bytes + reading_text.len(),
        "reading_line must add its exact UTF-8 byte length to retained_bytes",
    );

    let vp = (192.0, 18.0);
    let mut rt_base = Runtime::new(Screen { rows: vec![base] }, view, vp, Env::new(true, 1.0));
    let (px_base, masks_base) = render_grid_pixels_and_masks(&mut rt_base, vp, 1.0);
    let mut rt_read = Runtime::new(Screen { rows: vec![with_reading] }, view, vp, Env::new(true, 1.0));
    let (px_read, masks_read) = render_grid_pixels_and_masks(&mut rt_read, vp, 1.0);
    assert!(!masks_base.is_empty(), "test row must emit glyph instances");
    assert_eq!(placed_full(&rt_read), placed_full(&rt_base));
    assert_eq!(masks_read, masks_base);
    assert_eq!(px_read, px_base);
}
