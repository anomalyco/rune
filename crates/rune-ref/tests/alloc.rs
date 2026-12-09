#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
struct Counting;
thread_local! { static ALLOCS: Cell<usize> = const { Cell::new(0) }; }
fn bump() {
    ALLOCS.with(|c| c.set(c.get() + 1));
}
// SAFETY: forwards every allocation call to `System`, only counting allocations on this thread.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        bump();
        // SAFETY: delegates allocation with the caller's layout to `System`.
        unsafe { System.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        bump();
        // SAFETY: delegates zeroed allocation with the caller's layout to `System`.
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        // SAFETY: delegates deallocation of `p` and `l` to `System`.
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        bump();
        // SAFETY: delegates reallocation of `p`, `l` and `n` to `System`.
        unsafe { System.realloc(p, l, n) }
    }
}
#[global_allocator]
static A: Counting = Counting;

#[test]
fn steady_reference_frames_allocate_nothing() {
    let scene = rune_ref::generate::seeded(24, 8);
    let mut frame = rune_ref::Frame::new(64, 64, true);
    frame.render(&scene);
    let before = ALLOCS.with(Cell::get);
    for _ in 0..30 {
        frame.render(std::hint::black_box(&scene));
    }
    assert_eq!(ALLOCS.with(Cell::get) - before, 0);
}

#[test]
fn hash_only_render_skips_owner_map_allocations() {
    let scene = rune_ref::generate::seeded(24, 8);

    let before = ALLOCS.with(Cell::get);
    let mut without = rune_ref::Frame::new(scene.width, scene.height, false);
    let new_without = ALLOCS.with(Cell::get) - before;
    assert_eq!(new_without, 1, "hash-only Frame::new must allocate only rgba");
    assert!(without.owners.is_none());

    let before = ALLOCS.with(Cell::get);
    let mut with = rune_ref::Frame::new(scene.width, scene.height, true);
    let new_with = ALLOCS.with(Cell::get) - before;
    assert_eq!(new_with, 2, "provenance Frame::new allocates rgba and owners");
    assert_eq!(
        with.owners.as_ref().map(Vec::len),
        Some((scene.width * scene.height) as usize)
    );

    let before = ALLOCS.with(Cell::get);
    without.render(std::hint::black_box(&scene));
    assert_eq!(ALLOCS.with(Cell::get) - before, 0);

    let before = ALLOCS.with(Cell::get);
    with.render(std::hint::black_box(&scene));
    assert_eq!(ALLOCS.with(Cell::get) - before, 0);

    assert_eq!(without.rgba, with.rgba);
    assert_eq!(without.hash(), with.hash());

    let mut layer_scene = rune_ref::generate::scene(&[]);
    layer_scene.width = 32;
    layer_scene.height = 32;
    layer_scene.clear = [0.0, 0.0, 0.0, 1.0];
    let mk_prim = |node, source: &str, rect, fill, params| rune_ref::Primitive {
        node,
        source: source.into(),
        rect,
        radii: [0.0; 4],
        fill,
        border: [0.0; 4],
        params,
        uv: [0.0; 4],
        clip: rune_ref::NO_CLIP,
        fade: [0.0; 4],
        fade_origin: None,
        turn: None,
        clip_radii: None,
    };
    layer_scene.primitives = vec![
        mk_prim(
            1,
            "layer-open",
            [8.0, 8.0, 16.0, 16.0],
            [0.0, 0.0, 0.0, 0.5],
            [0.0, 8.0, 0.0, 0.0],
        ),
        mk_prim(
            42,
            "layer-child",
            [8.0, 8.0, 16.0, 16.0],
            [1.0, 0.0, 0.0, 1.0],
            [0.0, 0.0, 0.0, 1.0],
        ),
        mk_prim(1, "layer-close", [0.0; 4], [0.0; 4], [0.0, 9.0, 0.0, 0.0]),
    ];
    layer_scene.validate().unwrap();

    let mut layer_without = rune_ref::Frame::new(32, 32, false);
    let before = ALLOCS.with(Cell::get);
    layer_without.render(std::hint::black_box(&layer_scene));
    let layer_allocs_without = ALLOCS.with(Cell::get) - before;
    assert_eq!(
        layer_allocs_without, 1,
        "isolated layer without provenance must allocate only layer_buf"
    );

    let mut layer_with = rune_ref::Frame::new(32, 32, true);
    let before = ALLOCS.with(Cell::get);
    layer_with.render(std::hint::black_box(&layer_scene));
    let layer_allocs_with = ALLOCS.with(Cell::get) - before;
    assert_eq!(
        layer_allocs_with, 2,
        "isolated layer with provenance allocates layer_buf and layer_owners"
    );

    assert!(layer_without.owners.is_none());
    assert!(layer_without.blame(&layer_scene, 12, 12).is_none());
    assert_eq!(layer_without.rgba, layer_with.rgba);
    assert_eq!(layer_without.hash(), layer_with.hash());
    let blamed = layer_with.blame(&layer_scene, 12, 12).unwrap();
    assert_eq!(blamed.node, 42);
    assert_eq!(blamed.source, "layer-child");
    assert!(layer_with.blame(&layer_scene, 0, 0).is_none());
}
