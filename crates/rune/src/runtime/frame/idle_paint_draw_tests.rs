use std::cell::Cell;
use std::rc::Rc;

use crate::{Color, Cx, El, Env, Runtime, el};

fn chart(rev: &Rc<Cell<u64>>, _: &mut Cx<Rc<Cell<u64>>>) -> El {
    let phase = Rc::clone(rev);
    let leaf = el()
        .key("chart")
        .size(80.0, 20.0)
        .shape_with_rev(Rc::clone(rev), move |[_, h], _, shape| {
            shape.rect([0.0, 0.0, 8.0 + phase.get() as f32, h], Color::WHITE)
        });
    crate::col().key("root").child(leaf)
}

#[test]
fn ordinary_draw_without_pointer_motion_reuses_paint() {
    let mut rt = Runtime::new(
        Rc::new(Cell::new(0)),
        chart,
        (80.0, 20.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let paint = rt.core().paint_count();
    rt.frame(0.016);
    assert_eq!(rt.core().paint_count(), paint);
    assert_eq!(rt.core().paint.fast.idle_build_skips, 1);
}

#[test]
fn ordinary_draw_splices_a_passive_chart_revision() {
    let rev = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(Rc::clone(&rev), chart, (80.0, 20.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let build = rt.core().tree.build_gen;
    rev.set(12);
    rt.frame(0.016);
    assert_eq!(rt.core().tree.build_gen, build);
    assert!(!rt.core().has_dirty_versioned_shape());
    assert_eq!(rt.core().cache_counts().paint_misses, 1);
    let mut fresh = Runtime::new(rev, chart, (80.0, 20.0), Env::new(true, 1.0));
    fresh.frame(0.0);
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&rt.core().instances),
        bytemuck::cast_slice::<_, u8>(&fresh.core().instances)
    );
}
