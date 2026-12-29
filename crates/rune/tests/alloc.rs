#![allow(unsafe_code)]
//! Count the whole runtime frame, not only the spring evaluator. No GPU/driver allocations.
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use rune::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, text};

struct Counting;
thread_local! { static ALLOCS: Cell<usize> = const { Cell::new(0) }; }
fn bump() { ALLOCS.try_with(|c| c.set(c.get() + 1)).ok(); }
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
fn allocs() -> usize { ALLOCS.with(Cell::get) }

#[test]
fn disabled_trace_hooks_neither_format_nor_allocate() {
    struct Unformatted;
    impl std::fmt::Display for Unformatted {
        fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { panic!("disabled trace formatted an event") }
    }
    fn view(_: &(), _: &mut Cx<()>) -> El { rune::el().trace_name("shell") }
    let mut rt = Runtime::new((), view, (100.0, 100.0), Env { system_dark: true, scale: 1.0 });
    rt.frame(0.0);
    let element = rune::el();
    let before = allocs();
    let _named = element.trace_name("chip:Area").trace_namespace("gpui", "pill");
    assert!(allocs() - before <= 1, "trace labels share the element's cold storage");
    let before = allocs();
    for _ in 0..100 {
        rt.update(|_, tx| {
            assert!(!tx.tracing());
            tx.trace_event(Unformatted);
            tx.trace_channel("phase:recording", "phase", 1.0);
        });
        rt.trace_event(Unformatted);
        rt.trace_channel("shell.width", "position", 100.0);
    }
    assert_eq!(allocs() - before, 0);
}

#[test]
fn static_faded_container_planning_allocates_nothing() {
    use rune::{Color, Live, el};
    fn view(offset: &Live<[f32; 2]>, _: &mut Cx<Live<[f32; 2]>>) -> El {
        el().size(200.0, 200.0).opacity(0.5)
            .child(el().size(100.0, 100.0).fill(Color::WHITE))
            .child(el().size(100.0, 100.0).live_offset(offset).fill(Color::WHITE))
    }
    let mut rt = Runtime::new(Live::new([0.0; 2]), view, (200.0, 200.0), Env { system_dark: true, scale: 2.0 });
    rt.frame(0.0);
    rt.state.set([1.0; 2]);
    rt.frame(0.0);
    let before = allocs();
    for i in 0..60 {
        // Force presentation without rebuilding the static-opacity ancestor.
        rt.state.set([i as f32; 2]);
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(allocs() - before, 0, "static faded ancestor scope planning");
}

#[allow(clippy::ptr_arg, reason = "the view's state type is the signature's, by reference")]
fn view(body: &String, _: &mut Cx<String>) -> El {
    col().w_full().h(400.0).scroll(ScrollSpec { stick_bottom: true }).child(
        col().w_full().virtualize(80.0).growth(GrowthSpec::default()).child(
            col().key("row").w_full().streaming(true).child(text(body.clone()).key("body").wrap().w_full().reveal(0.18))
        )
    )
}

#[test]
fn streaming_presentation_allocates_nothing() {
    let mut rt = Runtime::new("hello ".repeat(120), view, (400.0, 400.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.state.truncate(360);
    rt.settle_all();
    rt.frame(0.0);
    rt.state.push_str(&"hello ".repeat(60));
    rt.invalidate();
    // Commit/shaping is separately budgeted; warm glyphs and scratch capacity before measuring.
    for _ in 0..4 { rt.frame(1.0 / 120.0); }
    let before = allocs();
    for _ in 0..30 { assert!(rt.frame(1.0 / 120.0)); }
    let count = allocs() - before;
    assert_eq!(count, 0, "presentation allocations across 30 streaming frames");
}

#[test]
fn streaming_presentation_with_many_rows_allocates_nothing() {
    #[allow(clippy::ptr_arg, reason = "the view's state type is the signature's, by reference")]
    fn many_rows(body: &String, _: &mut Cx<String>) -> El {
        let settled = (0..40).map(|i| col().key(format!("r{i}")).w_full().h(20.0));
        col().w_full().h(400.0).scroll(ScrollSpec { stick_bottom: true }).child(
            col().w_full().growth(GrowthSpec::default()).children(settled).child(
                col().key("tail").w_full().streaming(true).child(text(body.clone()).key("body").wrap().w_full().reveal(0.18))
            )
        )
    }
    let mut rt = Runtime::new("hello ".repeat(120), many_rows, (400.0, 400.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.state.truncate(360);
    rt.settle_all();
    rt.frame(0.0);
    rt.state.push_str(&"hello ".repeat(60));
    rt.invalidate();
    // Exercises the >32-row HashMap lookup path in SnapPhase::match_pinned_reflow once warmed.
    for _ in 0..4 { rt.frame(1.0 / 120.0); }
    let before = allocs();
    for _ in 0..30 { assert!(rt.frame(1.0 / 120.0)); }
    assert_eq!(allocs() - before, 0, "many-row (>32) streaming presentation allocations across 30 frames");
}

#[test]
fn live_publication_and_presentation_allocate_nothing() {
    use rune::{Color, Live, el};
    type State = (Live<f32>, Live<[f32; 2]>, Live<Color>);
    fn view(s: &State, _: &mut Cx<State>) -> El {
        el().size(200.0, 200.0).child(el().size(20.0, 20.0)
            .live_opacity(&s.0).live_offset(&s.1).live_fill(&s.2))
    }
    let state = (Live::new(1.0), Live::new([0.0, 0.0]), Live::new(Color::WHITE));
    let mut rt = Runtime::new(state, view, (200.0, 200.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let producer = (rt.state.0.clone(), rt.state.1.clone(), rt.state.2.clone());
    // Includes the very first publication on a new producer thread, not only warmed sets.
    std::thread::spawn(move || {
        let before = allocs();
        for i in 0..120 {
            producer.0.set(0.3 + i as f32 / 240.0);
            producer.1.set([i as f32, i as f32]);
            producer.2.set(Color { r: i as f32 / 120.0, ..Color::WHITE });
        }
        assert_eq!(allocs() - before, 0, "producer allocations");
    }).join().unwrap();
    rt.frame(0.0);
    let before = allocs();
    for i in 0..120 {
        rt.state.0.set(0.5 + i as f32 / 240.0);
        rt.state.1.set([i as f32, i as f32]);
        rt.state.2.set(Color { r: i as f32 / 120.0, ..Color::WHITE });
        rt.frame(1.0 / 120.0);
    }
    assert_eq!(allocs() - before, 0, "live CPU presentation allocations");
}

#[test]
fn scroll_edge_fades_allocate_nothing_per_frame() {
    use rune::{Color, el};
    fn view(faded: &bool, _: &mut Cx<bool>) -> El {
        let rows = (0..40).map(|i| el().key(format!("row{i}")).w_full().h(20.0).fill(Color::WHITE));
        let scroll = col().w_full().h(200.0).scroll(ScrollSpec { stick_bottom: false }).child(col().w_full().children(rows));
        if *faded { scroll.scroll_edge_fade(24.0) } else { scroll }
    }
    let gliding = |faded| {
        let mut rt = Runtime::new(faded, view, (200.0, 300.0), Env::new(true, 2.0));
        rt.frame(0.0);
        rt.fling(100.0, 100.0, -1500.0);
        for _ in 0..4 { rt.frame(1.0 / 120.0); }
        let before = allocs();
        let mut steady = 0usize;
        for f in 0..30 {
            let f0 = allocs();
            assert!(rt.frame(1.0 / 120.0), "still gliding");
            if f >= 2 { steady += allocs() - f0; }
        }
        (allocs() - before, steady)
    };
    let (faded, faded_steady) = gliding(true);
    let (plain, plain_steady) = gliding(false);
    assert_eq!(faded, plain, "edge fades add no per-frame allocations while scrolling");
    assert!(faded <= 2, "faded gliding scroll allocated {faded} times across 30 frames (at most one-time twin buffer growth)");
    assert!(plain <= 2, "plain gliding scroll allocated {plain} times across 30 frames (at most one-time twin buffer growth)");
    assert_eq!(faded_steady, 0, "faded gliding scroll allocates nothing per steady-state frame");
    assert_eq!(plain_steady, 0, "plain gliding scroll allocates nothing per steady-state frame");
}

#[test]
fn gliding_scroll_with_cold_parents_twins_inh_cold_and_allocates_nothing_steady() {
    use rune::{Color, el};
    // Rows with fills AND children populate `InhCold::snap_parent`. Once the first scroll frame
    // grows `inh_cold`, `keep_swap` must twin the alternating buffer on the very next frame so
    // steady-state gliding frames allocate nothing.
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let rows = (0..60).map(|i| {
            col().key(format!("row{i}")).w_full().h(40.0).fill(Color::WHITE)
                .child(el().key(format!("dot{i}")).size(8.0, 8.0))
        });
        col().w_full().h(200.0).scroll(ScrollSpec { stick_bottom: false }).child(col().w_full().children(rows))
    }
    let mut rt = Runtime::new((), view, (200.0, 300.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.fling(100.0, 100.0, -4000.0);
    // With spatial nodes enabled, pure-scroll frames skip `keep_swap` until the fling crosses
    // the overscanned cull window; warm past 3 full paint rebuilds so both alternating twin
    // buffers are sized for the interior window before measuring steady-state allocations.
    let mut warmup_rebuilds = 0usize;
    for _ in 0..60 {
        let hits_before = rt.core().paint.spatial.fast_scroll_hits;
        assert!(rt.frame(1.0 / 120.0), "still gliding during warmup");
        if rt.core().paint.spatial.fast_scroll_hits == hits_before {
            warmup_rebuilds += 1;
            if warmup_rebuilds >= 3 { break; }
        }
    }
    assert!(warmup_rebuilds >= 3, "expected 3 warmup rebuilds, got {warmup_rebuilds}");
    let (mut steady, mut measured_rebuilds) = (0usize, 0usize);
    for _ in 0..30 {
        let hits_before = rt.core().paint.spatial.fast_scroll_hits;
        let f0 = allocs();
        assert!(rt.frame(1.0 / 120.0), "still gliding");
        steady += allocs() - f0;
        if rt.core().paint.spatial.fast_scroll_hits == hits_before {
            measured_rebuilds += 1;
        }
    }
    assert!(measured_rebuilds >= 1, "expected at least one cull-window rebuild in steady window");
    assert_eq!(steady, 0, "gliding scroll with InhCold parents allocates nothing per steady-state frame");
}

#[test]
fn a_cached_ink_probe_allocates_nothing() {
    // Initialize fonts before ink records its cache epoch, and keep other test threads'
    // text systems from invalidating that epoch while we measure cache hits.
    let _families = rune::text::with_families("Inter", "IBM Plex Mono");
    let style = rune::TextStyle::new(12.0, 400.0);
    let first = rune::text::ink("⌘K", style);
    assert!(first.is_some());
    let before = allocs();
    for _ in 0..100 {
        assert_eq!(rune::text::ink("⌘K", style), first);
    }
    assert_eq!(allocs() - before, 0);
}

#[test]
fn text_lend_allocates_nothing() {
    let mut text = rune::text::TextSystem::default();
    // Warm thread-local LENT slot initialization once before counting.
    rune::text::lend(&mut text, || {});
    let before = allocs();
    for _ in 0..100 {
        rune::text::lend(&mut text, || {});
    }
    assert_eq!(allocs() - before, 0, "lend must not heap-allocate when swapping placeholder");
}

#[test]
fn small_overlay_text_atlas_stays_256_kib_and_steady_frames_allocate_nothing() {
    use rune::Color;
    #[cfg(feature = "cpu-boot")]
    use rune::render::cpu_boot::{Scene, Target, paint, record};

    fn bar(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 28.0).fill(Color::BLACK)
            .child(text("12:34 PM  82%").font(rune::TextStyle::new(13.0, 400.0)).color(Color::WHITE))
    }

    let mut rt = Runtime::new((), bar, (200.0, 28.0), Env::new(true, 2.0));
    rt.frame(0.0);
    assert_eq!(
        rt.text.atlas.data.len(),
        256 * 1024,
        "small overlay CPU glyph atlas must stay at 256 KiB instead of 4 MiB",
    );
    assert!(rt.text.atlas.pages.is_empty());

    // CPU-first painter and RCB1 recording round-trip must both handle the shorter 256 KiB page safely
    // and render identical non-blank pixels.
    #[cfg(feature = "cpu-boot")]
    {
        let size = (400, 56);
        let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, size, [0.0, 0.0, 0.0, 1.0]);
        let mut direct = vec![0u8; size.0 as usize * size.1 as usize * 4];
        paint(&scene, &mut Target::new(&mut direct, size.0, size.1), 1).expect("direct CPU paint");
        assert!(direct.as_chunks::<4>().0.iter().any(|p| p[0] > 0), "CPU painter drew text from 256 KiB atlas");

        let encoded = record::encode(&scene);
        let decoded = record::Recording::decode(&encoded).expect("RCB1 recording decodes shorter atlas page");
        let mut replayed = vec![0u8; size.0 as usize * size.1 as usize * 4];
        paint(&decoded.scene(), &mut Target::new(&mut replayed, size.0, size.1), 1).expect("replayed CPU paint");
        assert_eq!(direct, replayed, "RCB1 replay matches direct CPU paint byte for byte");
    }

    // Steady frames drawing known glyphs allocate nothing.
    rt.settle_all();
    rt.frame(0.0);
    let before = allocs();
    for _ in 0..30 {
        let _ = rt.frame(1.0 / 60.0);
    }
    assert_eq!(allocs() - before, 0, "steady frames with cached glyphs must allocate nothing");

    // Growing past 128 rows in a denser text scene doubles atlas.data cleanly and paints intact text.
    fn dense(_: &(), _: &mut Cx<()>) -> El {
        let mut root = col().size(400.0, 400.0).fill(Color::BLACK);
        for sz in [12.0, 16.0, 22.0, 30.0, 42.0, 56.0] {
            root = root.child(
                text("AaBbCcDdEeFfGgHhIiJjKkLlMmNnOoPpQqRrSsTtUuVvWwXxYyZz0123456789")
                    .font(rune::TextStyle::new(sz, 400.0))
                    .color(Color::WHITE),
            );
        }
        root
    }
    let mut dense_rt = Runtime::new((), dense, (400.0, 400.0), Env::new(true, 2.0));
    dense_rt.frame(0.0);
    assert!(dense_rt.text.atlas.data.len() >= 512 * 1024, "dense multi-size text grew atlas past 256 KiB");
    #[cfg(feature = "cpu-boot")]
    {
        let dsize = (800, 800);
        let dscene = Scene::new(&dense_rt.instances, &dense_rt.text.atlas, &dense_rt.images, dsize, [0.0, 0.0, 0.0, 1.0]);
        let mut dout = vec![0u8; dsize.0 as usize * dsize.1 as usize * 4];
        paint(&dscene, &mut Target::new(&mut dout, dsize.0, dsize.1), 1).expect("dense CPU paint");
        assert!(dout.as_chunks::<4>().0.iter().any(|p| p[0] > 0), "CPU painter drew text after atlas growth");
    }
}

#[test]
fn cached_fallback_material_steady_frames_allocate_nothing() {
    use rune::{Color, Live, SystemMaterial, el};
    fn view(offset: &Live<[f32; 2]>, _: &mut Cx<Live<[f32; 2]>>) -> El {
        el().size(320.0, 160.0).child(
            el().key("wrap").size(240.0, 80.0).live_offset(offset).child(
                el().key("cached-pill").size(240.0, 80.0).cache()
                    .child(el().absolute(10.0, 16.0).size(220.0, 48.0).radius(24.0).system_material(SystemMaterial::Glass))
                    .child(el().absolute(10.0, 68.0).size(40.0, 8.0).fill(Color::WHITE)),
            ),
        )
    }
    let off = Live::new([0.0, 0.0]);
    let mut rt = Runtime::new(off.clone(), view, (320.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);
    off.set([1.0, 0.0]);
    rt.frame(1.0 / 60.0);
    let before = allocs();
    for i in 1..=60 {
        let dx = i as f32;
        off.set([dx, 2.0]);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.system_materials().len(), 1);
        assert_eq!(rt.system_materials()[0].rect, [10.0 + dx, 18.0, 220.0, 48.0]);
    }
    assert_eq!(allocs() - before, 0, "cached fallback material recording/replay must allocate nothing in steady frames");
}

#[test]
fn steady_cpu_overlay_frame_allocates_nothing_and_default_gpu_frame_unchanged() {
    use rune::Color;
    #[cfg(feature = "cpu-boot")]
    use rune::RendererKind;
    #[cfg(feature = "cpu-boot")]
    use rune::render::cpu_boot::{CpuPainter, Scene, Target, attach_text};

    fn overlay_view(_: &(), cx: &mut Cx<()>) -> El {
        let card = col()
            .size(160.0, 48.0)
            .padding(8.0)
            .radius(10.0)
            .fill(Color { r: 0.1, g: 0.12, b: 0.16, a: 0.9 })
            .child(text("Candidate 1").font(rune::TextStyle::new(13.0, 400.0)).color(Color::WHITE));
        if cx.renderer_kind().is_cpu() { card } else { card.blur(8.0) }
    }

    // 1. Default RendererKind::Gpu steady frame still allocates nothing.
    let mut gpu_rt = Runtime::new((), overlay_view, (160.0, 48.0), Env::new(true, 1.0));
    gpu_rt.frame(0.0);
    gpu_rt.settle_all();
    gpu_rt.frame(0.0);
    let before_gpu = allocs();
    for _ in 0..30 {
        let _ = gpu_rt.frame(1.0 / 60.0);
    }
    assert_eq!(allocs() - before_gpu, 0, "default Gpu steady overlay frames must allocate nothing");

    // 2. Opt-in RendererKind::Cpu steady frame (runtime + transparent Scene + CpuPainter) allocates nothing.
    #[cfg(feature = "cpu-boot")]
    {
        let mut rt = Runtime::new((), overlay_view, (160.0, 48.0), Env::new(true, 1.0));
        rt.set_renderer_kind(RendererKind::Cpu);
        attach_text(&mut rt.text.atlas);
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(0.0);
        let size = (160u32, 48u32);
        let mut painter = CpuPainter::new(1);
        painter.fill_masks(&mut rt.text.atlas);
        let mut dib = vec![0u8; size.0 as usize * size.1 as usize * 4];
        let first_scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, size, [0.0; 4]).lcd(false);
        painter.paint(&first_scene, &mut Target::new(&mut dib, size.0, size.1)).expect("warm CPU overlay frame");

        let before_cpu = allocs();
        for _ in 0..30 {
            let _ = rt.frame(1.0 / 60.0);
            let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, size, [0.0; 4]).lcd(false);
            let painted = painter.paint(&scene, &mut Target::new(&mut dib, size.0, size.1)).expect("steady CPU overlay frame");
            assert!(painted.rects.is_empty());
        }
        assert_eq!(allocs() - before_cpu, 0, "steady CPU overlay frames must allocate nothing after warm-up");
    }
}

#[test]
fn overlay_send_pointer_steady_moves_allocate_nothing() {
    use rune::{App, AppSpec, OverlaySpec, PointerInput, el};
    fn view(_: &(), _: &mut Cx<()>) -> El { el().size(120.0, 40.0).hit() }
    let mut app = App::new(AppSpec::new("inject-alloc", (120.0, 40.0), || (), view));
    let handle = app.overlay(OverlaySpec::new("inject-alloc", (120.0, 40.0), view), ());
    // Warm each mutex once: on macOS `std::sync::Mutex` lazily allocates its `os_unfair_lock`
    // box on first lock (never again in steady state).
    handle.send_pointer(PointerInput::move_to(10.0, 10.0));
    let _ = handle.screen_to_local((0, 0));
    let before = allocs();
    for i in 0..500 {
        handle.send_pointer(PointerInput::move_to((i % 100) as f32, 20.0));
        let _ = handle.screen_to_local((i, i));
    }
    assert_eq!(allocs() - before, 0, "steady-state send_pointer moves and screen_to_local must allocate nothing");
}

#[test]
fn content_sized_fit_overlay_steady_frame_allocates_nothing() {
    use rune::{Color, ContentSizing, OverlayOptions, OverlaySpec};

    fn candidate_view(items: &Vec<&'static str>, _: &mut Cx<Vec<&'static str>>) -> El {
        col()
            .padding(8.0)
            .gap(4.0)
            .radius(8.0)
            .fill(Color { r: 0.08, g: 0.1, b: 0.14, a: 0.94 })
            .children(items.iter().map(|s| text(*s).font(rune::TextStyle::new(13.0, 400.0)).color(Color::WHITE)))
    }

    let _cfg = OverlaySpec::new("candidates", (0.0, 0.0), candidate_view)
        .options(OverlayOptions::default())
        .sizing(ContentSizing::Fit)
        .max_size((420.0, 320.0));

    let mut rt = Runtime::new(vec!["1. alpha", "2. beta", "3. gamma"], candidate_view, (140.0, 88.0), Env::new(true, 1.5));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    let before = allocs();
    for _ in 0..30 {
        let _ = rt.frame(1.0 / 60.0);
    }
    assert_eq!(allocs() - before, 0, "steady frames of a content-sized overlay must allocate nothing");
}

#[test]
fn sixty_hud_updates_allocate_nothing_and_keep_the_same_slot() {
    use rune::{Pixels, el};
    fn view(p: &Pixels, _: &mut Cx<Pixels>) -> El { el().size(112.0, 64.0).pixels(p) }
    let pixels = Pixels::new();
    pixels.set(224, 128, vec![0; 224 * 128 * 4]);
    let mut rt = Runtime::new(pixels.clone(), view, (112.0, 64.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let slot = rt.images.place(&pixels, [224.0, 128.0]).unwrap();
    let page = rt.images.pages[0].data().as_ptr();
    let buffers: Vec<_> = (0..60).map(|n| vec![n; 224 * 128 * 4]).collect();
    let mut stable = true;
    let before = allocs();
    for buffer in buffers {
        pixels.set(224, 128, buffer);
        stable &= rt.images.place(&pixels, [224.0, 128.0]) == Some(slot);
        rt.images.end_frame();
    }
    assert_eq!(allocs() - before, 0);
    assert!(stable && !slot.premultiplied, "streaming never selects a mip");
    assert_eq!(rt.images.pages[0].data().as_ptr(), page);
}

#[test]
fn sixty_replace_and_with_rgba_updates_allocate_nothing() {
    use rune::{Pixels, el};
    fn view(p: &Pixels, _: &mut Cx<Pixels>) -> El { el().size(112.0, 64.0).pixels(p) }
    let pixels = Pixels::new();
    let len = 224 * 128 * 4;
    let first = pixels.replace(224, 128, vec![0; len]);
    assert!(first.is_empty());
    let mut spare = vec![1u8; len];
    let mut rt = Runtime::new(pixels.clone(), view, (112.0, 64.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let slot = rt.images.place(&pixels, [224.0, 128.0]).unwrap();
    let page = rt.images.pages[0].data().as_ptr();
    let mut stable = true;
    let mut last_byte = 0u8;
    let before = allocs();
    for n in 2..62u8 {
        spare.fill(n);
        let returned = pixels.replace(224, 128, spare);
        last_byte = pixels.with_rgba(|w, h, bytes| {
            debug_assert_eq!((w, h), (224, 128));
            bytes[0]
        }).unwrap();
        spare = returned;
        stable &= rt.images.place(&pixels, [224.0, 128.0]) == Some(slot);
        rt.images.end_frame();
    }
    assert_eq!(allocs() - before, 0);
    assert_eq!(last_byte, 61);
    assert!(stable && !slot.premultiplied);
    assert_eq!(rt.images.pages[0].data().as_ptr(), page);
}

#[test]
fn image_cache_rgba_into_wakes_runtime_and_downscales_with_mips() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use rune::{ImageCache, Pixels, el};
    fn view(p: &Pixels, _: &mut Cx<Pixels>) -> El { el().size(37.0, 37.0).pixels(p) }

    let pixels = Pixels::new();
    let mut rt = Runtime::new(pixels.clone(), view, (37.0, 37.0), Env::new(true, 1.0));
    let live_wakes = Arc::new(AtomicUsize::new(0));
    let live_wakes_c = live_wakes.clone();
    rt.set_live_waker(Arc::new(move || { live_wakes_c.fetch_add(1, Ordering::SeqCst); }));
    rt.frame(0.0);

    let (tx, rx) = std::sync::mpsc::channel();
    let cache = ImageCache::new(Arc::new(move || { tx.send(()).ok(); }));
    let board: Vec<u8> = (0..256u32 * 256)
        .flat_map(|i| {
            let v = if (i % 256 + i / 256) % 2 == 0 { 0 } else { 255 };
            [v, v, v, 255]
        })
        .collect();
    cache.rgba_into(&pixels, 256, 256, board);
    rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap();

    assert_eq!(live_wakes.load(Ordering::SeqCst), 1, "rgba_into wakes the runtime showing target Pixels");
    assert!(rt.live_pending());
    rt.frame(0.01);
    let placed = rt.images.place(&pixels, [37.0, 37.0]).unwrap();
    assert!(placed.premultiplied);
    assert_eq!((placed.rect[2], placed.rect[3]), (64, 64));
}

#[test]
fn selector_warm_hits_allocate_nothing() {
    let input = rune::Tracked::new(7u64);
    let mut unrelated = rune::Tracked::new(0u64);
    // Prime the TLS version-table page for `unrelated` so its first write is not counted below.
    *unrelated = 1;
    let cache = rune::Selector::new();
    let first = cache.get(|| *input * 2);
    let before = allocs();
    for _ in 0..1_000 {
        let hit = cache.get(|| panic!("warm hit recomputed"));
        assert!(std::rc::Rc::ptr_eq(&first, &hit));
    }
    assert_eq!(allocs() - before, 0, "same-epoch ad-hoc selector hit outside a recording scope");

    // Unrelated writes bump mutation epoch: inline validation allocates 0 (not even ACTIVE_STACK).
    let before = allocs();
    for i in 2..=101 {
        *unrelated = i;
        let hit = cache.get(|| panic!("unrelated write recomputed"));
        assert!(std::rc::Rc::ptr_eq(&first, &hit));
    }
    assert_eq!(allocs() - before, 0, "new-epoch ad-hoc selector hit allocates nothing");

    // Ad-hoc selector reading an upstream owned Selector allocates 0 even across epoch bumps.
    let src = std::rc::Rc::new(rune::Tracked::new(std::cell::Cell::new(10u64)));
    let s = std::rc::Rc::clone(&src);
    let owned = rune::Selector::computed(move || s.get() / 2);
    let chained = rune::Selector::new();
    let c0 = chained.get(|| *owned.read() + 1);
    let before = allocs();
    for i in 102..=201 {
        *unrelated = i;
        let hit = chained.get(|| panic!("chained warm hit recomputed"));
        assert!(std::rc::Rc::ptr_eq(&c0, &hit));
    }
    assert_eq!(allocs() - before, 0, "chained ad-hoc -> computed hit allocates nothing");

    rune::tracked_reads(|| {
        // Warm enclosing recorder's selector dep storage once, then count only warm hits.
        let _ = cache.get(|| panic!("warm hit priming recorder"));
        let before = allocs();
        let hit = cache.get(|| panic!("warm hit in a parent recorder"));
        assert!(std::rc::Rc::ptr_eq(&first, &hit));
        assert_eq!(allocs() - before, 0, "cache hit with an enclosing recorder");
    });
}

#[test]
fn memo_with_selector_deps_cache_hits_allocate_nothing() {
    struct State {
        src: std::rc::Rc<rune::Tracked<std::cell::Cell<u32>>>,
        unrelated: rune::Tracked<u32>,
        sel: rune::Selector<u32>,
        many_triggers: Vec<std::rc::Rc<rune::Tracked<std::cell::Cell<u32>>>>,
        many_sels: Vec<rune::Selector<u32>>,
        inner_builds: Cell<usize>,
        memo_allocs: Cell<usize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        // Measure `rune::memo` directly (excluding unrelated Runtime::frame commit bookkeeping).
        // Empty `String::new()` allocates 0 bytes on call; inner `region` sits beneath an unkeyed
        // wrapper so `memo` does not emit a replaced-key debug warning.
        let before = allocs();
        let out = rune::memo(String::new(), 0u64, || {
            rune::el().child(rune::region("inner", || {
                s.inner_builds.set(s.inner_builds.get() + 1);
                let mut total = *s.sel.read();
                for extra in &s.many_sels {
                    total += *extra.read();
                }
                rune::el().size(total as f32, 16.0)
            }))
        });
        s.memo_allocs.set(s.memo_allocs.get() + (allocs() - before));
        out
    }

    // 1. Single selector (<= INLINE_DEP_CAP = 8): 0 heap allocs on same-epoch, unrelated-epoch,
    //    AND equal-cutoff pull validation.
    let src = std::rc::Rc::new(rune::Tracked::new(std::cell::Cell::new(10u32)));
    let sr = std::rc::Rc::clone(&src);
    let sel = rune::Selector::computed(move || sr.get() / 2);
    let mut unrelated = rune::Tracked::new(0u32);
    *unrelated = 1;
    let state = State {
        src: std::rc::Rc::clone(&src),
        unrelated,
        sel,
        many_triggers: Vec::new(),
        many_sels: Vec::new(),
        inner_builds: Cell::new(0),
        memo_allocs: Cell::new(0),
    };
    let mut rt = Runtime::new(state, view, (200.0, 200.0), Env::default());
    rt.frame(0.0);
    // Prime first hit so one-time `nested_scratch` growth and `RUNE_REGION_MISS` env probe settle.
    rt.invalidate();
    rt.frame(0.0);
    assert_eq!(rt.state.inner_builds.get(), 1);

    // Same-epoch hits: 0 allocations inside `rune::memo`.
    rt.state.memo_allocs.set(0);
    for _ in 0..20 {
        rt.invalidate();
        rt.frame(0.0);
    }
    assert_eq!(rt.state.memo_allocs.get(), 0, "same-epoch memo+selector hits must allocate 0");
    assert_eq!(rt.state.inner_builds.get(), 1);

    // Unrelated Tracked writes (new epoch every frame): inline validation allocates 0.
    rt.state.memo_allocs.set(0);
    for i in 2..=21 {
        rt.update(|s, _| *s.unrelated = i);
        rt.frame(0.0);
    }
    assert_eq!(rt.state.memo_allocs.get(), 0, "unrelated-write memo+selector hits must allocate 0");
    assert_eq!(rt.state.inner_builds.get(), 1);

    // Measure standalone selector recompute allocations once so we can verify memo's DepScratch
    // adds literally 0 heap allocations on top of the selector's own recompute.
    let one_sel_rt = {
        let t = std::rc::Rc::new(rune::Tracked::new(std::cell::Cell::new(0u32)));
        let tc = std::rc::Rc::clone(&t);
        let s = rune::Selector::computed(move || tc.get() / 2);
        let _ = s.read();
        t.set(1);
        rune::Tracked::touch(&t);
        let _ = s.revalidate();
        (t, s)
    };
    let b_reval = allocs();
    one_sel_rt.0.set(0);
    rune::Tracked::touch(&one_sel_rt.0);
    assert!(!one_sel_rt.1.revalidate());
    let single_recompute_allocs = allocs() - b_reval;

    // Equal-cutoff pull validation (<= 8 deps, inline stack buffer): 0 extra heap allocations.
    rt.state.memo_allocs.set(0);
    for i in 0..20 {
        rt.update(|s, _| {
            s.src.set(10 + (i % 2)); // 10/2 == 11/2 == 5 (early cutoff)
            rune::Tracked::touch(&s.src);
        });
        rt.frame(0.0);
    }
    assert_eq!(rt.state.inner_builds.get(), 1, "equal cutoff skips nested region rebuild");
    assert_eq!(
        rt.state.memo_allocs.get(),
        single_recompute_allocs * 20,
        "inline DepScratch must add 0 heap allocations on top of selector recompute"
    );

    // Unequal output DOES invalidate enclosing memo and rebuilds inner region.
    rt.update(|s, _| {
        s.src.set(20); // 20/2 = 10 != 5
        rune::Tracked::touch(&s.src);
    });
    rt.frame(0.0);
    assert_eq!(rt.state.inner_builds.get(), 2, "unequal selector output must rebuild enclosing memo");

    // 2. 13 selectors (> INLINE_DEP_CAP = 8): same-epoch and unrelated-write hits validate inline
    //    with 0 allocations, and pooled overflow equal-cutoff reuses the pooled Vec with 0 growth.
    let many_triggers: Vec<_> =
        (0..12).map(|i| std::rc::Rc::new(rune::Tracked::new(std::cell::Cell::new(i * 2u32)))).collect();
    let many_sels: Vec<_> = many_triggers
        .iter()
        .map(|t| {
            let t = std::rc::Rc::clone(t);
            rune::Selector::computed(move || t.get() / 2)
        })
        .collect();
    let src2 = std::rc::Rc::new(rune::Tracked::new(std::cell::Cell::new(10u32)));
    let sr2 = std::rc::Rc::clone(&src2);
    let sel2 = rune::Selector::computed(move || sr2.get() / 2);
    let mut unrelated2 = rune::Tracked::new(0u32);
    *unrelated2 = 1;
    let mut rt_many = Runtime::new(
        State {
            src: src2,
            unrelated: unrelated2,
            sel: sel2,
            many_triggers,
            many_sels,
            inner_builds: Cell::new(0),
            memo_allocs: Cell::new(0),
        },
        view,
        (200.0, 200.0),
        Env::default(),
    );
    rt_many.frame(0.0);
    // Prime first hit on rt_many's fresh MemoCache so its `nested_scratch` settles once.
    rt_many.invalidate();
    rt_many.frame(0.0);
    assert_eq!(rt_many.state.inner_builds.get(), 1);

    rt_many.state.memo_allocs.set(0);
    for i in 2..=21 {
        rt_many.update(|s, _| *s.unrelated = i);
        rt_many.frame(0.0);
    }
    assert_eq!(rt_many.state.memo_allocs.get(), 0, "13-selector unrelated-write hits must allocate 0");
    assert_eq!(rt_many.state.inner_builds.get(), 1);

    // Warm pooled 13-slot DepScratch once.
    rt_many.update(|s, _| {
        s.many_triggers[0].set(1);
        rune::Tracked::touch(&s.many_triggers[0]);
    });
    rt_many.frame(0.0);
    assert_eq!(rt_many.state.inner_builds.get(), 1);

    rt_many.state.memo_allocs.set(0);
    for i in 0..20 {
        rt_many.update(|s, _| {
            s.many_triggers[0].set(i % 2);
            rune::Tracked::touch(&s.many_triggers[0]);
        });
        rt_many.frame(0.0);
    }
    assert_eq!(rt_many.state.inner_builds.get(), 1);
    assert_eq!(
        rt_many.state.memo_allocs.get(),
        single_recompute_allocs * 20,
        "pooled overflow DepScratch must add 0 heap allocations on top of selector recompute"
    );
}
#[test]
fn memo_selector_cutoff_guard_reentry_panic_and_adhoc_parity() {
    use std::cell::RefCell;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::rc::Rc;

    struct State {
        _items: Rc<rune::Tracked<RefCell<Vec<u32>>>>,
        idx: Rc<rune::Tracked<Cell<usize>>>,
        item: rune::Selector<u32>,
        valid: rune::Selector<bool>,
        parity_in: rune::Tracked<u32>,
        parity: rune::Selector<bool>,
        reenter_tick: Rc<rune::Tracked<Cell<u32>>>,
        reenter_sel: rune::Selector<u32>,
        builds: Cell<usize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        rune::memo("e2e-outer", 0u64, || {
            rune::el().child(rune::region("e2e-inner", || {
                s.builds.set(s.builds.get() + 1);
                let v = if *s.valid.read() { *s.item.read() } else { 0 };
                let even = *s.parity.get_eq(|| (*s.parity_in).is_multiple_of(2));
                let r = *s.reenter_sel.read();
                rune::el().size((v + r + u32::from(even)) as f32, 16.0)
            }))
        })
    }

    let items = Rc::new(rune::Tracked::new(RefCell::new(vec![42u32])));
    let idx = Rc::new(rune::Tracked::new(Cell::new(0usize)));
    let (it_item, idx_item) = (Rc::clone(&items), Rc::clone(&idx));
    let item = rune::Selector::computed_named("e2e-item", move || it_item.borrow()[idx_item.get()]);
    let (it_valid, idx_valid) = (Rc::clone(&items), Rc::clone(&idx));
    let valid = rune::Selector::computed_named("e2e-valid", move || idx_valid.get() < it_valid.borrow().len());
    assert!(item.id() < valid.id());

    let reenter_tick = Rc::new(rune::Tracked::new(Cell::new(0u32)));
    let rt_tick = Rc::clone(&reenter_tick);
    let reenter_sel = rune::Selector::computed_named("e2e-reenter", move || {
        let _ = rune::memo::layout("probe");
        rt_tick.get() / 2
    });

    let mut rt = Runtime::new(
        State {
            _items: items,
            idx,
            item,
            valid,
            parity_in: rune::Tracked::new(2),
            parity: rune::Selector::new(),
            reenter_tick,
            reenter_sel,
            builds: Cell::new(0),
        },
        view,
        (200.0, 200.0),
        Env::default(),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.builds.get(), 1);
    assert_eq!(rt.state.item.evaluations(), 1);

    // Re-entrant `memo::layout` during equal-cutoff validation causes zero RefCell collision.
    rt.update(|s, _| {
        s.reenter_tick.set(1);
        rune::Tracked::touch(&s.reenter_tick);
    });
    rt.frame(0.0);
    assert_eq!(rt.state.builds.get(), 1);

    // Pre-revalidated ad-hoc equal output cuts off the enclosing memo.
    rt.update(|s, _| {
        *s.parity_in = 4;
        let _ = s.parity.get_eq(|| (*s.parity_in).is_multiple_of(2));
    });
    rt.frame(0.0);
    assert_eq!(rt.state.builds.get(), 1);

    // Equal-value and unequal-value ad-hoc key switches with zero Tracked writes must rebuild.
    let _ = rt.state.parity.get_or_compute_eq("alt-eq", || true);
    rt.invalidate();
    rt.frame(0.0);
    assert_eq!(rt.state.builds.get(), 2);
    let _ = rt.state.parity.get_or_compute("alt-ne", || false);
    rt.invalidate();
    rt.frame(0.0);
    assert_eq!(rt.state.builds.get(), 3);

    // Un-revalidated ad-hoc input mutation conservatively rebuilds.
    rt.update(|s, _| *s.parity_in = 6);
    rt.frame(0.0);
    assert_eq!(rt.state.builds.get(), 4);

    // Moving index out of bounds validates `valid` before lower-id `item` (no OOB panic).
    rt.update(|s, _| {
        s.idx.set(1);
        rune::Tracked::touch(&s.idx);
    });
    rt.frame(0.0);
    assert_eq!(rt.state.builds.get(), 5);
    assert_eq!(rt.state.item.evaluations(), 1);

    // Panic inside selector during frame validation unwinds without poisoning SCOPES.
    let boom = Rc::new(rune::Tracked::new(Cell::new(false)));
    let b = Rc::clone(&boom);
    let flaky = rune::Selector::computed_named("e2e-flaky", move || {
        if b.get() { panic!("boom during memo validation"); }
        7u32
    });
    let mut rt_flaky = Runtime::new(
        (boom, flaky),
        |st: &(Rc<rune::Tracked<Cell<bool>>>, rune::Selector<u32>), _| {
            rune::memo("flaky-m", 0u64, || rune::el().child(rune::region("flaky-r", || rune::el().size(*st.1.read() as f32, 10.0))))
        },
        (100.0, 100.0),
        Env::default(),
    );
    rt_flaky.frame(0.0);
    rt_flaky.update(|st, _| {
        st.0.set(true);
        rune::Tracked::touch(&st.0);
    });
    assert!(catch_unwind(AssertUnwindSafe(|| rt_flaky.frame(0.0))).is_err());
    rt_flaky.update(|st, _| {
        st.0.set(false);
        rune::Tracked::touch(&st.0);
    });
    rt_flaky.frame(0.0);
    assert_eq!(*rt_flaky.state.1.peek().expect("recovered"), 7);
}
#[test]
fn marquee_steady_frames_allocate_nothing() {
    use rune::{Color, Easing, LoopSpec, el, row};
    fn marquee_view(_: &(), _: &mut Cx<()>) -> El {
        let spec = LoopSpec::slide(8.0, [0.0, 0.0], [-0.5, 0.0]).easing(Easing::LINEAR).fps(30.0);
        el().size(320.0, 48.0).child(
            el().absolute(32.0, 12.0)
                .size(200.0, 24.0)
                .clip_fade(12.0, 0.0, 12.0, 0.0)
                .child(
                    row()
                        .w(360.0)
                        .h(24.0)
                        .gap(12.0)
                        .looping(spec)
                        .child(el().size(48.0, 16.0).fill(Color::WHITE))
                        .child(text("Steady marquee").color(Color::WHITE))
                        .child(el().size(48.0, 16.0).fill(Color::WHITE)),
                ),
        )
    }
    let mut rt = Runtime::new((), marquee_view, (320.0, 48.0), Env::new(true, 2.0));
    for _ in 0..8 {
        assert!(!rt.frame(1.0 / 30.0));
    }
    let before = allocs();
    for _ in 0..30 {
        assert!(!rt.frame(1.0 / 30.0));
    }
    assert_eq!(allocs() - before, 0, "steady marquee presentation frames must allocate nothing");
}

#[test]
fn plain_text_input_copies_backing_text_once_not_twice() {
    use rune::{TextEdit, TextStyle, text_input};
    let style = TextStyle::new(14.0, 400.0);
    let empty = TextEdit::new("");
    let large = TextEdit::new("x".repeat(65_536));
    let mut concealed_large = TextEdit::new("x".repeat(65_536));
    concealed_large.set_concealed([0..8]);
    let revealed_secret = TextEdit::new("s".repeat(65_536)).secure().revealed(true);

    // Warm up style interning and thread-locals before counting allocations.
    drop(text_input(&empty, style));
    drop(text_input(&large, style));

    let count_for = |edit: &TextEdit| -> usize {
        let before = allocs();
        let el = text_input(edit, style);
        let delta = allocs() - before;
        drop(el);
        delta
    };

    let empty_allocs = count_for(&empty);
    // Repeated rebuilds of an unchanged plain text_input must perform only 1 extra allocation
    // for the cloned `TextEdit::text`, never a second full-text copy for `TextSpec::content`.
    for _ in 0..4 {
        let plain_allocs = count_for(&large);
        assert_eq!(
            plain_allocs - empty_allocs,
            1,
            "plain text_input must copy backing text once (edit.clone), not twice (got {plain_allocs} vs empty {empty_allocs})"
        );
    }

    // Transformed and revealed-secure fields still allocate their own owned display string.
    let revealed_allocs = count_for(&revealed_secret);
    assert_eq!(
        revealed_allocs - empty_allocs,
        2,
        "revealed secure text_input stays on the owned display path"
    );
    let concealed_allocs = count_for(&concealed_large);
    assert!(
        concealed_allocs >= empty_allocs + 2,
        "concealed text_input allocates transformed display text (got {concealed_allocs} vs empty {empty_allocs})"
    );
}
