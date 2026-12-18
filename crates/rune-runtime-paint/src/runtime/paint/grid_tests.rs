use super::*;

fn sample_inst(x: f32) -> Instance {
    Instance {
        rect: [x, 1.0, 8.0, 16.0],
        radii: [0.0; 4],
        fill: [1.0, 1.0, 1.0, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: [0.0, 0.0, 200.0, 200.0],
        fade: [0; 4],
    }
}

fn make_drawn(instances: Vec<Instance>, pages: Vec<(u16, u32)>) -> DrawnRow {
    DrawnRow::new(
        1,
        0.0,
        [0.0, 200.0],
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        false,
        false,
        instances,
        pages,
        0,
    )
}

#[test]
fn drawn_row_reuses_buffers_across_invalidations_and_applies_2x_hysteresis() {
    let style = crate::TextStyle::new(14.0, 400.0);
    let row = GridRow::new("hello", Vec::new(), style);

    let mut initial_insts = Vec::with_capacity(16);
    initial_insts.extend((0..16).map(|i| sample_inst(i as f32)));
    let mut initial_pages = Vec::with_capacity(4);
    initial_pages.extend_from_slice(&[(0, 100), (1, 200)]);
    *row.drawn.borrow_mut() = Some(make_drawn(initial_insts, initial_pages));

    let (inst_ptr, inst_cap, pages_ptr, pages_cap) = {
        let d = row.drawn.borrow();
        let d = d.as_ref().unwrap();
        (
            d.instances.as_ptr(),
            d.instances.capacity(),
            d.pages.as_ptr(),
            d.pages.capacity(),
        )
    };
    assert_eq!((inst_cap, pages_cap), (16, 4));

    // Taking and clearing preserves both allocations and leaves the slot empty if uncacheable.
    let (prev_insts, mut prev_pages) = row.drawn.borrow_mut().take().unwrap().into_buffers();
    assert!(row.drawn.borrow().is_none());
    assert!(prev_insts.is_empty() && prev_pages.is_empty());
    assert_eq!(
        (prev_insts.as_ptr(), prev_insts.capacity()),
        (inst_ptr, inst_cap)
    );
    assert_eq!(
        (prev_pages.as_ptr(), prev_pages.capacity()),
        (pages_ptr, pages_cap)
    );

    // Within the 2x hysteresis window (16 <= 12 * 2, 4 <= max(1 * 2, 4)): both pointers stay put.
    let src_12: Vec<Instance> = (0..12).map(|i| sample_inst(100.0 + i as f32)).collect();
    prev_pages.push((2, 50));
    let (insts_12, pages_1) = refill_drawn_buffers(prev_insts, &src_12, prev_pages);
    assert_eq!(
        (insts_12.as_ptr(), insts_12.capacity(), insts_12.len()),
        (inst_ptr, 16, 12)
    );
    assert_eq!(insts_12[11].rect[0], 111.0);
    assert_eq!((pages_1.as_ptr(), pages_1.capacity()), (pages_ptr, 4));
    assert_eq!(pages_1, [(2, 50)]);

    // Exact 2x boundary (cap 16, len 8): still reused without shrinking.
    let (prev_insts, mut prev_pages) = make_drawn(insts_12, pages_1).into_buffers();
    let src_8: Vec<Instance> = (0..8).map(|i| sample_inst(i as f32)).collect();
    prev_pages.push((0, 10));
    let (insts_8, pages_8) = refill_drawn_buffers(prev_insts, &src_8, prev_pages);
    assert_eq!(
        (insts_8.as_ptr(), insts_8.capacity(), insts_8.len()),
        (inst_ptr, 16, 8)
    );
    assert_eq!((pages_8.as_ptr(), pages_8.capacity()), (pages_ptr, 4));

    // Strictly past 2x (cap 16, len 7): shrinks instances down to 7.
    let src_7: Vec<Instance> = (0..7).map(|i| sample_inst(200.0 + i as f32)).collect();
    let (insts_7, _) = refill_drawn_buffers(insts_8, &src_7, pages_8);
    assert_eq!((insts_7.len(), insts_7.capacity()), (7, 7));
    assert_eq!(insts_7[6].rect[0], 206.0);

    // Non-empty shrinks clamp at `DRAWN_MIN_RETAINED_CAP` to avoid 1-item churn.
    let src_1 = [sample_inst(42.0)];
    let mut big_pages = Vec::with_capacity(16);
    big_pages.push((3, 77));
    let (insts_1, pages_small) = refill_drawn_buffers(Vec::with_capacity(16), &src_1, big_pages);
    assert_eq!(
        (insts_1.len(), insts_1.capacity()),
        (1, DRAWN_MIN_RETAINED_CAP)
    );
    assert_eq!(insts_1[0].rect[0], 42.0);
    assert_eq!(
        (pages_small.len(), pages_small.capacity()),
        (1, DRAWN_MIN_RETAINED_CAP)
    );
    assert_eq!(pages_small, [(3, 77)]);

    // Emptied dense row drops all slack capacity back to 0.
    let (insts_empty, pages_empty) =
        refill_drawn_buffers(Vec::with_capacity(32), &[], Vec::with_capacity(16));
    assert_eq!((insts_empty.len(), insts_empty.capacity()), (0, 0));
    assert_eq!((pages_empty.len(), pages_empty.capacity()), (0, 0));
}

#[test]
fn laid_row_shares_rc_cells_and_reports_retained_bytes() {
    let empty_a = empty_laid_cells();
    let empty_b = empty_laid_cells();
    assert!(empty_a.is_empty());
    assert!(Rc::ptr_eq(&empty_a, &empty_b));

    let line = Rc::new(crate::text::BrokenParagraph::default());
    let laid_empty = LaidRow {
        scale: 1.0f32.to_bits(),
        width: 80.0f32.to_bits(),
        epoch: 1,
        flow: crate::el::Flow::Ltr,
        line: Rc::clone(&line),
        cells: empty_a,
    };
    assert_eq!(
        laid_empty.retained_vec_bytes(),
        std::mem::size_of::<LaidRow>()
    );

    let cells: Rc<[Rc<crate::text::BrokenParagraph>]> = Rc::from([
        Rc::new(crate::text::BrokenParagraph::default()),
        Rc::new(crate::text::BrokenParagraph::default()),
    ]);
    let laid_two = LaidRow {
        scale: 1.0f32.to_bits(),
        width: 80.0f32.to_bits(),
        epoch: 1,
        flow: crate::el::Flow::Ltr,
        line: Rc::clone(&line),
        cells: Rc::clone(&cells),
    };
    assert_eq!(
        laid_two.retained_vec_bytes(),
        std::mem::size_of::<LaidRow>()
            + 2 * std::mem::size_of::<Rc<crate::text::BrokenParagraph>>(),
    );
    let view = LaidRowRef {
        line,
        cells: Rc::clone(&laid_two.cells),
        cached: true,
    };
    assert!(view.cached);
    assert!(Rc::ptr_eq(&laid_two.cells, &view.cells));
}
