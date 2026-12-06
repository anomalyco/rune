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
    let ja = parley::fontique::Language::parse("ja").ok();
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
    assert_eq!(std::mem::size_of::<El>(), 192);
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
