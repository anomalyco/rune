use super::{CachedWidths, SCRATCH_CAP, ShapeScratchGuard, UnitMode, UnitPlan, WidthSource};

#[test]
fn shape_scratch_reuses_and_trims_capacity_across_reentry() {
    let mut text = String::new();
    let mut ranges = Vec::with_capacity(128);
    for i in 0..128usize {
        let start = text.len();
        text.push_str(&i.to_string());
        ranges.push((start, text.len()));
        text.push(' ');
    }
    let dup_start = text.len();
    text.push('0');
    let dup_end = text.len();

    let before_idx_cap = {
        let mut outer = ShapeScratchGuard::take();
        let s = outer.0.as_mut().expect("outer scratch active");
        for (i, &(start, end)) in ranges.iter().enumerate() {
            s.plans.push(UnitPlan {
                start,
                end,
                word_end: end,
                first: 0,
                last: 0,
                inked: 1,
                mode: UnitMode::Prefix(WidthSource::Measured(i)),
            });
            s.spans.push(i as u32);
            s.prefix_ends.push(i as u32);
            s.cached_widths.push(CachedWidths::Single(i as f32));
            s.run_units.insert(&text, start, end, 1, WidthSource::Measured(i));
            s.uncached.push((start, end, i, 1));
        }
        assert_eq!(s.run_units.get(&text, &text[dup_start..dup_end], 1), Some(WidthSource::Measured(0)));
        assert_eq!(s.run_units.get(&text, &text[dup_start..dup_end], 2), None);
        assert!(s.plans.capacity() >= 128);
        assert!(s.run_units.index.capacity() >= 128);

        let inner = ShapeScratchGuard::take();
        let inner_s = inner.0.as_ref().expect("inner scratch active");
        assert!(inner_s.plans.is_empty());
        assert!(inner_s.run_units.entries.is_empty());
        drop(inner);

        s.run_units.index.capacity()
    };

    let reused = ShapeScratchGuard::take();
    let s = reused.0.as_ref().expect("reused scratch active");
    assert!(s.plans.is_empty() && s.plans.capacity() >= SCRATCH_CAP && s.plans.capacity() < 128);
    assert!(s.spans.is_empty() && s.spans.capacity() >= SCRATCH_CAP && s.spans.capacity() < 128);
    assert!(s.prefix_ends.is_empty() && s.prefix_ends.capacity() >= SCRATCH_CAP && s.prefix_ends.capacity() < 128);
    assert!(s.cached_widths.is_empty() && s.cached_widths.capacity() >= SCRATCH_CAP && s.cached_widths.capacity() < 128);
    assert!(s.uncached.is_empty() && s.uncached.capacity() >= SCRATCH_CAP && s.uncached.capacity() < 128);
    assert!(
        s.run_units.entries.is_empty()
            && s.run_units.entries.capacity() >= SCRATCH_CAP
            && s.run_units.entries.capacity() < 128
    );
    assert!(
        s.run_units.index.is_empty()
            && s.run_units.index.capacity() > 0
            && s.run_units.index.capacity() < before_idx_cap
    );
}
