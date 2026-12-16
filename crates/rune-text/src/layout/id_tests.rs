use super::*;

#[test]
fn restamping_a_layout_always_advances_its_id() {
    let layout = BrokenParagraph::empty();
    assert_eq!(of(&layout), None);
    let first = stamp(&layout);
    let second = stamp(&layout);
    assert_ne!(first, 0);
    assert!(second > first);
    assert_eq!(of(&layout), Some(second));
}

#[test]
fn clear_resets_inline_stamp_for_recycled_or_unstamped_use() {
    let mut layout = BrokenParagraph::empty();
    let id = stamp(&layout);
    assert_eq!(of(&layout), Some(id));
    layout.clear();
    assert_eq!(of(&layout), None);
    let next = stamp(&layout);
    assert!(next > id);
    forget(&layout);
    assert_eq!(of(&layout), None);
}

#[test]
fn lookup_never_stamps_and_live_layouts_never_evict_each_other() {
    let unstamped = BrokenParagraph::empty();
    assert_eq!(of(&unstamped), None);
    assert_eq!(of(&unstamped), None);

    let layouts: Vec<(BrokenParagraph, LayoutId)> = (0..128)
        .map(|_| {
            let bp = BrokenParagraph::empty();
            let id = stamp(&bp);
            (bp, id)
        })
        .collect();
    for (bp, id) in &layouts {
        assert_eq!(of(bp), Some(*id));
    }
}

#[test]
fn clone_and_direct_rebreak_reset_inline_layout_id() {
    let mut bp = BrokenParagraph::empty();
    let stamped = stamp(&bp);
    assert_eq!(of(&bp), Some(stamped));

    let cloned = bp.clone();
    assert_eq!(of(&cloned), None, "cloning BrokenParagraph must reset inline layout_id");
    assert_eq!(of(&bp), Some(stamped), "cloning must not disturb source layout_id");

    let mut scratch = crate::engine::breaker::BreakerScratch::default();
    let shaped = crate::engine::shaped::ShapedParagraph::empty();
    let params = crate::engine::breaker::BreakParams::default();
    bp.rebreak_into(shaped, &params, &mut scratch);
    assert_eq!(of(&bp), None, "direct rebreak_into must clear stale inline layout_id");
}
