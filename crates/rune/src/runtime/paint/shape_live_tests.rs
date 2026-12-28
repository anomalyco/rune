#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use crate::el::{PassiveShapeMode, ShapeBuilder};
use crate::render::Instance;
use crate::runtime::RuntimeCore;
use crate::window::Presented;
use crate::{
    Color, Cx, El, Env, LiveRev, LiveShape, Runtime, Shape, Tx, canvas_live, canvas_with_live, col,
    el, icon, row,
};

const BAR_A: Color = Color { r: 0.2, g: 0.75, b: 0.45, a: 1.0 };
const BAR_B: Color = Color { r: 0.9, g: 0.35, b: 0.2, a: 1.0 };
const SIBLING: Color = Color { r: 0.16, g: 0.2, b: 0.28, a: 1.0 };

static SPINNER_ARC: crate::Icon = crate::Icon {
    name: "shape-live-test-arc",
    view: 16.0,
    body: r#"<path d="M8 2A6 6 0 0 1 13.258 10.89" stroke="currentColor" stroke-width="2" stroke-linecap="round" fill="none"/>"#,
};

fn surface_config(width: u32, height: u32) -> rune_gpu::SurfaceConfiguration {
    rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width,
        height,
        present_mode: rune_gpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    }
}

fn draw_n_rects(count: usize, width: f32, height: f32, color: Color, mut shape: Shape) -> Shape {
    if count == 0 {
        return shape;
    }
    let step = (width / (count as f32 + 1.0)).max(2.0);
    for i in 0..count {
        let x = i as f32 * step;
        shape = shape.rect([x, 1.0, (step * 0.7).max(2.0), (height - 2.0).max(2.0)], color);
    }
    shape
}

fn assert_bit_identical<S: 'static>(actual: &Runtime<S>, expected: &Runtime<S>, label: &str) {
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&actual.core().instances),
        bytemuck::cast_slice::<Instance, u8>(&expected.core().instances),
        "{label}: instances differ (actual len={}, expected len={})",
        actual.core().instances.len(),
        expected.core().instances.len(),
    );
    assert_eq!(actual.core().hit.hits, expected.core().hit.hits, "{label}: hits differ");
    assert_eq!(actual.core().paint.drawn, expected.core().paint.drawn, "{label}: drawn rects differ");
}

fn idx_of<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core()
        .tree
        .find_slot(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node with key {key:?}"))
}

fn assert_live_handle_traits<T: Clone + Default + std::fmt::Debug + Send + Sync + 'static>() {}

#[test]
fn live_shape_and_rev_traits_eq_dedup_capacity_recycle_and_unlocked_callback() {
    assert_live_handle_traits::<LiveShape>();
    assert_live_handle_traits::<LiveRev>();
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);

    let shape = LiveShape::default();
    assert!(shape.get().is_empty());
    assert_eq!(shape.rev(), 0);

    let woke = Arc::new(AtomicUsize::new(0));
    let wake = crate::live::Wake::new({
        let woke = Arc::clone(&woke);
        Arc::new(move || {
            woke.fetch_add(1, Ordering::SeqCst);
        })
    });
    let _shape_sub = shape.source.subscribe(&wake);

    // Equal set (empty -> empty) is a no-op with zero wake.
    assert!(!shape.set(Shape::new()));
    assert_eq!(shape.rev(), 0);
    assert_eq!(woke.load(Ordering::SeqCst), 0);

    // First distinct set wakes once (keep a cap >= 32 buffer directly in `current`).
    let s1_expected = draw_n_rects(4, 100.0, 20.0, BAR_A, Shape::new());
    let s1 = draw_n_rects(4, 100.0, 20.0, BAR_A, Shape::with_capacity(32));
    assert!(shape.set(s1));
    assert_eq!(shape.rev(), 1);
    assert_eq!(shape.get(), s1_expected);
    assert_eq!(woke.load(Ordering::SeqCst), 1);

    // Re-setting an equal shape does not bump rev or wake (and stashes its cap >= 32 buffer in spare).
    assert!(wake.take_visible());
    assert!(!shape.set(draw_n_rects(4, 100.0, 20.0, BAR_A, Shape::with_capacity(32))));
    assert_eq!(shape.rev(), 1);
    assert_eq!(woke.load(Ordering::SeqCst), 1);

    // Both ping-pong slots now have cap >= 32, and the callback runs unlocked so `.get()` succeeds.
    let seen_caps = RefCell::new(Vec::<usize>::new());
    let saw_inner_len = Cell::new(0usize);
    assert!(shape.update(|buf| {
        assert!(buf.is_empty(), "update buffer must be cleared before callback");
        seen_caps.borrow_mut().push(buf.ops.capacity());
        saw_inner_len.set(shape.get().ops.len());
        draw_n_rects(5, 100.0, 20.0, BAR_B, buf)
    }));
    assert_eq!(saw_inner_len.get(), 4, "mutex must not be held during LiveShape::update callback");
    assert_eq!(shape.rev(), 2);

    // Subsequent updates receive the cleared, capacity-recycled Shape buffer (>= 32 ops).
    assert!(shape.update(|buf| {
        assert!(buf.is_empty(), "update buffer must be cleared before callback");
        seen_caps.borrow_mut().push(buf.ops.capacity());
        draw_n_rects(3, 100.0, 20.0, BAR_A, buf)
    }));
    // Equal update returns false, keeps rev unchanged, and still returns the recycled buffer to spare.
    assert!(wake.take_visible());
    let rev_before = shape.rev();
    assert!(!shape.update(|buf| {
        seen_caps.borrow_mut().push(buf.ops.capacity());
        draw_n_rects(3, 100.0, 20.0, BAR_A, buf)
    }));
    assert_eq!(shape.rev(), rev_before);
    assert!(shape.update(|buf| {
        seen_caps.borrow_mut().push(buf.ops.capacity());
        draw_n_rects(2, 100.0, 20.0, BAR_B, buf)
    }));
    let caps = seen_caps.borrow();
    assert!(caps.iter().all(|&c| c >= 32), "expected all recycled caps >= 32, got {caps:?}");

    // LiveRev starts at 0, bumps monotonically, and wakes on every bump.
    let rev = LiveRev::default();
    let _rev_sub = rev.source.subscribe(&wake);
    assert!(wake.take_visible());
    let before_woke = woke.load(Ordering::SeqCst);
    assert_eq!(rev.get(), 0);
    assert_eq!(rev.bump(), 1);
    assert_eq!(rev.get(), 1);
    assert_eq!(woke.load(Ordering::SeqCst), before_woke + 1);
    assert_eq!(rev.bump(), 2);
    assert_eq!(rev.get(), 2);
}

#[test]
fn live_shape_and_live_rev_update_under_tx_live_only_with_zero_view_rebuilds() {
    struct St {
        shape: LiveShape,
        rev: LiveRev,
        cursor_x: Rc<Cell<f32>>,
        views: Rc<Cell<usize>>,
        build_calls: Rc<Cell<usize>>,
        build_caps: Rc<RefCell<Vec<usize>>>,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        st.views.set(st.views.get() + 1);
        let cx = Rc::clone(&st.cursor_x);
        let calls = Rc::clone(&st.build_calls);
        let caps = Rc::clone(&st.build_caps);
        col()
            .size(200.0, 120.0)
            .on_pointer_move_local(|st: &mut St, ev, tx| {
                st.cursor_x.set(ev.x);
                st.shape.update(|buf| buf.rect([ev.x, 4.0, 14.0, 20.0], BAR_A));
                st.rev.bump();
                tx.live_only();
            })
            .child(
                row()
                    .key("sibling")
                    .size(200.0, 20.0)
                    .child(el().key("sib_a").size(60.0, 20.0).fill(SIBLING))
                    .child(el().key("sib_b").size(60.0, 20.0).fill(SIBLING)),
            )
            .child(canvas_live(&st.shape).key("live_s").size(200.0, 40.0))
            .child(
                canvas_with_live(&st.rev, move |[w, h], scale, mut buf| {
                    calls.set(calls.get() + 1);
                    caps.borrow_mut().push(buf.ops.capacity());
                    if buf.ops.capacity() < 16 {
                        buf = Shape::with_capacity(16);
                    }
                    let x = cx.get().clamp(0.0, w - 1.0);
                    let line_w = (1.0 / scale).max(0.5);
                    buf.rect([x, 0.0, line_w, h], BAR_B)
                        .rect([0.0, h * 0.5, w, line_w], BAR_B)
                })
                .key("live_r")
                .size(200.0, 40.0),
            )
    }

    let make_fresh = |x: f32| {
        let shape = LiveShape::new(Shape::new().rect([x, 4.0, 14.0, 20.0], BAR_A));
        let st = St {
            shape,
            rev: LiveRev::new(),
            cursor_x: Rc::new(Cell::new(x)),
            views: Rc::new(Cell::new(0)),
            build_calls: Rc::new(Cell::new(0)),
            build_caps: Rc::new(RefCell::new(Vec::new())),
        };
        let mut r = Runtime::new(st, view, (200.0, 120.0), Env::new(true, 2.0));
        r.check_live_only(false);
        r.frame(0.0);
        r
    };

    let views = Rc::new(Cell::new(0));
    let build_calls = Rc::new(Cell::new(0));
    let build_caps = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        St {
            shape: LiveShape::new(Shape::new().rect([10.0, 4.0, 14.0, 20.0], BAR_A)),
            rev: LiveRev::new(),
            cursor_x: Rc::new(Cell::new(10.0)),
            views: Rc::clone(&views),
            build_calls: Rc::clone(&build_calls),
            build_caps: Rc::clone(&build_caps),
        },
        view,
        (200.0, 120.0),
        Env::new(true, 2.0),
    );
    rt.check_live_only(false);
    rt.core_mut().paint.keep.or_insert().strict_check = true;
    rt.frame(0.0);
    // Warm PaintKeep cleanly.
    rt.frame(1.0 / 60.0);
    let commits0 = rt.stats.commits;
    assert_eq!(views.get(), 1);
    assert_eq!(build_calls.get(), 1);

    for (step, x) in [24.0f32, 68.0, 132.0, 180.0].into_iter().enumerate() {
        rt.pointer_move(x, 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.stats.commits, commits0, "step {step}: tx.live_only must not commit");
        assert_eq!(views.get(), 1, "step {step}: App::view must not rebuild");
        assert_eq!(rt.core().paint.keep.or_init().check_mismatches, 0, "step {step}: PaintKeep check mismatch");
        assert_eq!(rt.core().paint.keep.or_init().last_kept, 3, "step {step}: unchanged sibling subtree (3 nodes) must be reused");
        let fresh = make_fresh(x);
        assert_bit_identical(&rt, &fresh, &format!("live_only step {step} x={x}"));
        assert!(rt.core().rests(), "step {step}: runtime must return to rest after painting live update");
    }

    assert_eq!(build_calls.get(), 5);
    assert!(
        build_caps.borrow()[1..].iter().all(|&c| c >= 16),
        "canvas_with_live must recycle Shape op capacity: {:?}",
        build_caps.borrow(),
    );

    // Re-enabling debug live_only self-check across a >250ms move produces zero warnings.
    rt.check_live_only(true);
    rt.pointer_move(95.0, 60.0);
    rt.frame(0.5);
    assert!(rt.live_only_warnings().is_empty(), "unexpected live_only warnings: {:?}", rt.live_only_warnings());
}

#[test]
fn cross_thread_live_shape_and_live_rev_wake_idle_window_and_invalidate_idle_paint_stamp() {
    struct St {
        live_shape: LiveShape,
        live_rev: LiveRev,
        shared_bars: Arc<AtomicU32>,
        passive_rev: Rc<Cell<u64>>,
        views: Rc<Cell<usize>>,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        st.views.set(st.views.get() + 1);
        let shared = Arc::clone(&st.shared_bars);
        let p_rev = Rc::clone(&st.passive_rev);
        let p_rev_c = Rc::clone(&st.passive_rev);
        col()
            .size(160.0, 90.0)
            .child(el().key("sib").size(160.0, 20.0).fill(SIBLING))
            .child(el().key("ls").size(160.0, 20.0).live_shape(&st.live_shape))
            .child(
                el().key("lr").size(160.0, 20.0).shape_with_live(&st.live_rev, move |[w, h], _, sh| {
                    let n = shared.load(Ordering::Acquire) as usize;
                    draw_n_rects(n, w, h, BAR_B, sh)
                }),
            )
            .child(
                el().key("pr").size(160.0, 20.0).shape_with_rev(p_rev, move |[w, h], _, sh| {
                    let n = p_rev_c.get() as usize;
                    draw_n_rects(n, w, h, BAR_A, sh)
                }),
            )
    }

    let make_fresh = |ls_n: usize, lr_n: u32, pr_n: u64| {
        let mut r = Runtime::new(
            St {
                live_shape: LiveShape::new(draw_n_rects(ls_n, 160.0, 20.0, BAR_A, Shape::new())),
                live_rev: LiveRev::new(),
                shared_bars: Arc::new(AtomicU32::new(lr_n)),
                passive_rev: Rc::new(Cell::new(pr_n)),
                views: Rc::new(Cell::new(0)),
            },
            view,
            (160.0, 90.0),
            Env::new(true, 1.0),
        );
        r.frame(0.0);
        r
    };

    let live_shape = LiveShape::new(draw_n_rects(1, 160.0, 20.0, BAR_A, Shape::new()));
    let live_rev = LiveRev::new();
    let shared_bars = Arc::new(AtomicU32::new(1));
    let passive_rev = Rc::new(Cell::new(1));
    let views = Rc::new(Cell::new(0));

    let mut rt = Runtime::new(
        St {
            live_shape: live_shape.clone(),
            live_rev: live_rev.clone(),
            shared_bars: Arc::clone(&shared_bars),
            passive_rev: Rc::clone(&passive_rev),
            views: Rc::clone(&views),
        },
        view,
        (160.0, 90.0),
        Env::new(true, 1.0),
    );
    let woke = Arc::new(AtomicUsize::new(0));
    rt.set_live_waker({
        let woke = Arc::clone(&woke);
        Arc::new(move || {
            woke.fetch_add(1, Ordering::SeqCst);
        })
    });
    let cfg = surface_config(160, 90);
    rt.frame(0.0);
    let mut presented = None;
    Presented::record(&mut presented, &rt, &cfg, false);
    let commits0 = rt.stats.commits;

    // Quiet frame at rest hits IdlePaintStamp skip.
    let skips_before = rt.core().paint.fast.or_init().idle_build_skips;
    RuntimeCore::with_passive_shape_mode_in(&mut rt, Runtime::core_mut, PassiveShapeMode::Hold, |r| {
        r.frame(1.0 / 60.0);
    });
    assert_eq!(rt.core().paint.fast.or_init().idle_build_skips, skips_before + 1, "unchanged quiet frame must skip build");
    assert!(presented.as_ref().unwrap().unchanged(&rt, &cfg, false, None));

    // Passive bump alone MUST stay held and keep skipping idle build (preserves #4174).
    passive_rev.set(2);
    assert!(!rt.core().has_dirty_active_shape());
    assert!(rt.core().has_dirty_versioned_shape());
    assert!(rt.core().rests());
    RuntimeCore::with_passive_shape_mode_in(&mut rt, Runtime::core_mut, PassiveShapeMode::Hold, |r| {
        r.frame(1.0 / 60.0);
    });
    assert_eq!(rt.core().paint.fast.or_init().idle_build_skips, skips_before + 2, "passive bump must keep idle skip");
    assert!(presented.as_ref().unwrap().unchanged(&rt, &cfg, false, None));

    // Background thread updates LiveShape: wakes window, leaves rest, invalidates IdlePaintStamp.
    let woke0 = woke.load(Ordering::SeqCst);
    let ls_bg = live_shape.clone();
    std::thread::spawn(move || {
        assert!(ls_bg.update(|sh| draw_n_rects(4, 160.0, 20.0, BAR_A, sh)));
    })
    .join()
    .unwrap();
    assert_eq!(woke.load(Ordering::SeqCst), woke0 + 1, "cross-thread LiveShape update must wake host");
    assert!(rt.core().live_pending());
    assert!(!rt.core().rests());
    assert!(rt.core().has_dirty_active_shape());

    // Quiet Hold frame repaints the active LiveShape immediately while holding passive rev 1.
    let skips_mid = rt.core().paint.fast.or_init().idle_build_skips;
    RuntimeCore::with_passive_shape_mode_in(&mut rt, Runtime::core_mut, PassiveShapeMode::Hold, |r| {
        r.frame(1.0 / 60.0);
    });
    assert_eq!(rt.core().paint.fast.or_init().idle_build_skips, skips_mid, "active LiveShape must not skip idle build");
    assert!(!rt.core().has_dirty_active_shape());
    assert!(rt.core().has_dirty_versioned_shape(), "passive rev 2 remains pending until on_quiet_will_draw");
    assert!(!presented.as_ref().unwrap().unchanged(&rt, &cfg, false, None), "active update must turn quiet frame Drawn");
    assert_bit_identical(&rt, &make_fresh(4, 1, 1), "Hold pass draws LiveShape=4 while holding passive=1");

    // Host promotes dirty passive shape via splice (active shape already painted!).
    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert!(rt.core().paint.fast.or_init().last_repaint_spliced);
    assert!(!rt.core().has_dirty_versioned_shape());
    assert_bit_identical(&rt, &make_fresh(4, 1, 2), "after quiet promotion LiveShape=4, passive=2");
    Presented::record(&mut presented, &rt, &cfg, false);

    // Next unchanged quiet frame skips again.
    RuntimeCore::with_passive_shape_mode_in(&mut rt, Runtime::core_mut, PassiveShapeMode::Hold, |r| {
        r.frame(1.0 / 60.0);
    });
    assert_eq!(rt.core().paint.fast.or_init().idle_build_skips, skips_mid + 1);

    // Background thread bumps LiveRev; even if the wake bit is drained beforehand, IdlePaintStamp
    // still detects the new active revision and refuses to skip build!
    let woke1 = woke.load(Ordering::SeqCst);
    let lr_bg = live_rev.clone();
    let sb_bg = Arc::clone(&shared_bars);
    std::thread::spawn(move || {
        sb_bg.store(5, Ordering::Release);
        assert_eq!(lr_bg.bump(), 1);
    })
    .join()
    .unwrap();
    assert_eq!(woke.load(Ordering::SeqCst), woke1 + 1, "cross-thread LiveRev::bump must wake host");
    assert!(rt.core_mut().take_live_wake(), "wake must be armed before draining");

    let skips_before_lr = rt.core().paint.fast.or_init().idle_build_skips;
    RuntimeCore::with_passive_shape_mode_in(&mut rt, Runtime::core_mut, PassiveShapeMode::Hold, |r| {
        r.frame(1.0 / 60.0);
    });
    assert_eq!(
        rt.core().paint.fast.or_init().idle_build_skips,
        skips_before_lr,
        "IdlePaintStamp must reject skip when LiveRev changed even with frame_quiet == true",
    );
    assert!(!presented.as_ref().unwrap().unchanged(&rt, &cfg, false, None));
    assert_bit_identical(&rt, &make_fresh(4, 5, 2), "Hold pass draws LiveRev=5");
    assert_eq!(rt.stats.commits, commits0, "zero view commits across both cross-thread updates");
    assert_eq!(views.get(), 1);
    assert!(rt.core().rests());
}

#[test]
fn live_shape_and_live_rev_empty_non_empty_transitions_and_splice_bit_identity() {
    struct St {
        ls: LiveShape,
        lr: LiveRev,
        lr_count: Rc<Cell<usize>>,
        alpha: f32,
    }

    fn overlapping_rects(count: usize, color: Color, mut shape: Shape) -> Shape {
        for i in 0..count {
            let x = i as f32 * 6.0;
            shape = shape.rect([x, 2.0, 14.0, 16.0], color);
        }
        shape
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let c = Rc::clone(&st.lr_count);
        col()
            .size(160.0, 80.0)
            .child(el().key("before").size(160.0, 10.0).fill(SIBLING))
            .child(canvas_live(&st.ls).key("ls").size(160.0, 24.0).opacity(st.alpha))
            .child(
                canvas_with_live(&st.lr, move |_, _, sh| overlapping_rects(c.get(), BAR_B, sh))
                    .key("lr")
                    .size(160.0, 24.0)
                    .opacity(st.alpha),
            )
            .child(el().key("after").size(160.0, 10.0).fill(SIBLING))
    }

    for alpha in [1.0f32, 0.5] {
        let ls = LiveShape::default();
        let lr = LiveRev::new();
        let lr_count = Rc::new(Cell::new(0));
        let mut rt = Runtime::new(
            St { ls: ls.clone(), lr: lr.clone(), lr_count: Rc::clone(&lr_count), alpha },
            view,
            (160.0, 80.0),
            Env::new(true, 1.0),
        );
        rt.core_mut().paint.keep.or_insert().strict_check = true;
        rt.frame(0.0);
        let commits0 = rt.stats.commits;

        let sequence = [(0, 0), (1, 0), (4, 2), (0, 3), (2, 0), (0, 0), (1, 1), (3, 4), (0, 0)];
        for &(sn, rn) in &sequence {
            ls.update(|sh| overlapping_rects(sn, BAR_A, sh));
            if lr_count.get() != rn {
                lr_count.set(rn);
                lr.bump();
            }
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.stats.commits, commits0);
            assert_eq!(rt.core().paint.keep.or_init().check_mismatches, 0);

            let mut fresh = Runtime::new(
                St {
                    ls: LiveShape::new(overlapping_rects(sn, BAR_A, Shape::new())),
                    lr: LiveRev::new(),
                    lr_count: Rc::new(Cell::new(rn)),
                    alpha,
                },
                view,
                (160.0, 80.0),
                Env::new(true, 1.0),
            );
            fresh.frame(0.0);
            assert_bit_identical(&rt, &fresh, &format!("alpha={alpha} sn={sn} rn={rn}"));
        }
    }

    // Direct leaf splice of an active LiveShape (e.g. concurrent bump caught in on_quiet_will_draw)
    // matches a fresh runtime bit-for-bit across 0 -> 3 -> 1 -> 0 and clears idle_stamp.
    let ls = LiveShape::default();
    let lr = LiveRev::new();
    let lr_count = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        St { ls: ls.clone(), lr: lr.clone(), lr_count: Rc::clone(&lr_count), alpha: 1.0 },
        view,
        (160.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    for sn in [3usize, 1, 0, 2] {
        assert!(ls.set(overlapping_rects(sn, BAR_A, Shape::new())));
        assert!(rt.core().has_dirty_active_shape());
        assert!(rt.core_mut().repaint_dirty_versioned_shapes());
        assert!(rt.core().paint.fast.or_init().last_repaint_spliced, "sn={sn}: expected in-place leaf splice");
        assert!(rt.core().paint.fast.or_init().idle_stamp.is_none(), "sn={sn}: active splice must invalidate idle_stamp");
        assert!(!rt.core().has_dirty_active_shape());
        let mut fresh = Runtime::new(
            St {
                ls: LiveShape::new(overlapping_rects(sn, BAR_A, Shape::new())),
                lr: LiveRev::new(),
                lr_count: Rc::new(Cell::new(0)),
                alpha: 1.0,
            },
            view,
            (160.0, 80.0),
            Env::new(true, 1.0),
        );
        fresh.frame(0.0);
        assert_bit_identical(&rt, &fresh, &format!("active splice sn={sn}"));
    }
}

#[test]
fn live_shape_cache_invalidation_reuse_resize_subscription_and_loop_step() {
    struct St {
        show: bool,
        tick: u32,
        ls: LiveShape,
        lr: LiveRev,
        lr_calls: Rc<Cell<usize>>,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let mut root = col()
            .size(160.0, 100.0)
            .child(
                icon(&SPINNER_ARC, 16.0)
                    .key("spin")
                    .color(Color::WHITE)
                    .looping(rune_motion::LoopSpec::rotation(1.0)),
            )
            .child(el().key("counter").size(10.0 + st.tick as f32, 10.0).fill(SIBLING));
        if st.show {
            let lr_c = st.lr.clone();
            let calls = Rc::clone(&st.lr_calls);
            root = root.child(
                col()
                    .key("cached")
                    .cache()
                    .size(120.0, 50.0)
                    .child(canvas_live(&st.ls).key("ls").size(120.0, 20.0))
                    .child(
                        canvas_with_live(&st.lr, move |[w, h], _, sh| {
                            calls.set(calls.get() + 1);
                            let frac = 0.25 + (lr_c.get() as f32) * 0.25;
                            sh.rect([0.0, 0.0, (w * frac).min(w), h], BAR_B)
                        })
                        .key("lr")
                        .size(120.0, 20.0),
                    ),
            );
        }
        root
    }

    let ls = LiveShape::new(Shape::new().view_box(100.0, 20.0).rect([0.0, 0.0, 50.0, 20.0], BAR_A));
    let lr = LiveRev::new();
    let lr_calls = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        St { show: true, tick: 0, ls: ls.clone(), lr: lr.clone(), lr_calls: Rc::clone(&lr_calls) },
        view,
        (160.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.wall_start = Some(crate::time::now());
    rt.frame(0.0);

    // Subscriptions installed for both LiveShape and LiveRev.
    let sub_ls = rt.core().frame.live_subscription(ls.source.id()).expect("LiveShape subscribed");
    let sub_lr = rt.core().frame.live_subscription(lr.source.id()).expect("LiveRev subscribed");
    let epoch_ls0 = rt.core().tree.node(idx_of(&rt, "ls")).epoch;
    let cache_id = rt.core().tree.node(idx_of(&rt, "cached")).id;
    let sig0 = rt.core().paint.node_caches.or_init()[&cache_id].signature;
    rt.core_mut().text.atlas.resident_caches.insert(cache_id.0, sig0);

    // Unrelated commit keeps LiveShape's node epoch (same_for_reuse) and reuses Arc<Subscription>s.
    rt.update(|st, tx| {
        tx.instant();
        st.tick = 1;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().tree.node(idx_of(&rt, "ls")).epoch, epoch_ls0, "LiveShape should preserve keep_epoch");
    assert!(Arc::ptr_eq(&rt.core().frame.live_subscription(ls.source.id()).unwrap(), &sub_ls));
    assert!(Arc::ptr_eq(&rt.core().frame.live_subscription(lr.source.id()).unwrap(), &sub_lr));

    // Mutating LiveShape invalidates enclosing El::cache signature and declines loop_step even in Hold.
    assert!(ls.set(Shape::new().view_box(100.0, 20.0).rect([0.0, 0.0, 80.0, 20.0], BAR_A)));
    assert!(rt.core_mut().take_live_wake());
    RuntimeCore::with_passive_shape_mode_in(&mut rt, Runtime::core_mut, PassiveShapeMode::Hold, |r| {
        assert_eq!(r.core_mut().loop_step(1.0 / 60.0), Err("versioned shape changed"));
    });
    rt.frame(1.0 / 60.0);
    let sig1 = rt.core().paint.node_caches.or_init()[&cache_id].signature;
    assert_ne!(sig1, sig0, "LiveShape update must invalidate enclosing El::cache signature");
    rt.core_mut().text.atlas.resident_caches.insert(cache_id.0, sig1);

    // Unchanged frame with resident cache elides painting without re-invoking the LiveRev closure.
    let calls_before_elide = lr_calls.get();
    rt.frame(1.0 / 60.0);
    assert_eq!(lr_calls.get(), calls_before_elide, "unchanged resident El::cache must elide LiveRev builder");

    // Bumping LiveRev breaks cache elision, re-invokes closure, and produces a new cache signature.
    lr.bump();
    rt.frame(1.0 / 60.0);
    assert_eq!(lr_calls.get(), calls_before_elide + 1, "LiveRev bump must invalidate enclosing El::cache");
    let sig2 = rt.core().paint.node_caches.or_init()[&cache_id].signature;
    assert_ne!(sig2, sig1, "LiveRev bump must invalidate enclosing El::cache signature");

    // ShapeBuilder for LiveShape hits its cached Rc<Shape> across size/scale changes.
    let sb = ShapeBuilder::new_live_shape(ls.clone());
    let a = sb.resolve([100.0, 20.0], 1.0, PassiveShapeMode::Live).unwrap();
    let b = sb.resolve([240.0, 48.0], 2.0, PassiveShapeMode::Live).unwrap();
    assert!(Rc::ptr_eq(&a, &b), "LiveShape builder cache should hit across resize/scale");

    // Unmounting prunes both subscriptions cleanly.
    rt.update(|st, tx| {
        tx.instant();
        st.show = false;
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.core().frame.live_subscription(ls.source.id()).is_none());
    assert!(rt.core().frame.live_subscription(lr.source.id()).is_none());
    assert!(rt.core().tree.versioned_shape_nodes.is_empty());
}

#[test]
fn concurrent_background_writer_never_panics_keep_check_or_swallows_latest_rev() {
    struct St {
        ls: LiveShape,
        lr: LiveRev,
        val: Arc<AtomicU32>,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let val = Arc::clone(&st.val);
        col()
            .size(120.0, 60.0)
            .child(el().key("sib").size(120.0, 10.0).fill(SIBLING))
            .child(canvas_live(&st.ls).key("ls").size(120.0, 20.0).opacity(0.75))
            .child(
                canvas_with_live(&st.lr, move |[w, h], _, sh| {
                    let n = (val.load(Ordering::Acquire) as usize) % 6;
                    draw_n_rects(n, w, h, BAR_B, sh)
                })
                .key("lr")
                .size(120.0, 20.0)
                .opacity(0.75),
            )
    }

    let ls = LiveShape::default();
    let lr = LiveRev::new();
    let val = Arc::new(AtomicU32::new(0));
    let mut rt = Runtime::new(
        St { ls: ls.clone(), lr: lr.clone(), val: Arc::clone(&val) },
        view,
        (120.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let done = Arc::new(AtomicBool::new(false));
    let writer = {
        let ls = ls.clone();
        let lr = lr.clone();
        let val = Arc::clone(&val);
        let done = Arc::clone(&done);
        std::thread::spawn(move || {
            for k in 1u32..=400 {
                let n = (k as usize) % 6;
                ls.update(|sh| draw_n_rects(n, 120.0, 20.0, BAR_A, sh));
                val.store(k, Ordering::Release);
                lr.bump();
            }
            done.store(true, Ordering::Release);
        })
    };

    while !done.load(Ordering::Acquire) {
        rt.frame(1.0 / 120.0);
        assert_eq!(rt.core().paint.keep.or_init().check_mismatches, 0);
    }
    writer.join().unwrap();

    // Drain at most a couple pending woken frames until resting; final pixels MUST match rev 400.
    for _ in 0..4 {
        if rt.core().rests() && !rt.core().has_dirty_active_shape() {
            break;
        }
        rt.frame(1.0 / 120.0);
        assert_eq!(rt.core().paint.keep.or_init().check_mismatches, 0);
    }
    assert!(rt.core().rests());
    assert!(!rt.core().has_dirty_active_shape());

    let final_n = 400usize % 6;
    let mut fresh = Runtime::new(
        St {
            ls: LiveShape::new(draw_n_rects(final_n, 120.0, 20.0, BAR_A, Shape::new())),
            lr: LiveRev::new(),
            val: Arc::new(AtomicU32::new(400)),
        },
        view,
        (120.0, 60.0),
        Env::new(true, 1.0),
    );
    fresh.frame(0.0);
    assert_bit_identical(&rt, &fresh, "after concurrent writer settles");
}

#[test]
fn live_shape_updates_while_previous_keyed_live_shape_exits() {
    struct Pages {
        second: bool,
        a: LiveShape,
        b: LiveShape,
    }

    fn bar(w: f32) -> Shape {
        Shape::new().rect([0.0, 0.0, w, 10.0], BAR_A)
    }

    fn view(s: &Pages, _: &mut Cx<Pages>) -> El {
        let page = if s.second {
            col().key("b").child(canvas_live(&s.b).size(200.0, 10.0))
        } else {
            col().key("a").child(canvas_live(&s.a).size(200.0, 10.0))
        };
        col().child(page.children((0..8).map(|_| el().size(20.0, 4.0).fill(SIBLING))))
    }

    let make = |copies: bool| {
        let a = LiveShape::new(bar(5.0));
        let b = LiveShape::new(bar(20.0));
        let handle = b.clone();
        let mut rt = Runtime::new(
            Pages { second: false, a, b },
            view,
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.set_paint_keep_copies(copies);
        for _ in 0..10 {
            rt.frame(1.0 / 60.0);
        }
        rt.update(|s, _| s.second = true);
        rt.frame(1.0 / 60.0);
        (rt, handle)
    };

    let (mut verify_rt, verify_b) = make(false);
    let (mut copy_rt, copy_b) = make(true);

    let from_summary = verify_rt.core().tree.versioned_shape_nodes.clone();
    assert_eq!(from_summary.len(), 2, "both exiting and incoming live shapes must be tracked");
    assert!(from_summary.is_sorted(), "summary versioned_shape_nodes must be sorted: {from_summary:?}");
    verify_rt.core_mut().refresh_node_flags();
    assert_eq!(
        verify_rt.core().tree.versioned_shape_nodes, from_summary,
        "full-scan refresh_node_flags must keep versioned_shape_nodes sorted identically"
    );

    for step in 1..=30 {
        let want = 20.0 + step as f32;
        verify_b.set(bar(want));
        copy_b.set(bar(want));
        verify_rt.frame(1.0 / 60.0);
        copy_rt.frame(1.0 / 60.0);
        assert!(verify_rt.core().tree.versioned_shape_nodes.is_sorted());
        assert_eq!(verify_rt.paint_keep_mismatches(), 0, "step {step}: paint keep mismatch");
        assert_bit_identical(&copy_rt, &verify_rt, &format!("live shape swap step {step}"));
    }
}

#[test]
fn live_shapes_keep_updating_after_slot_compaction() {
    const COUNT: usize = 6;
    struct State {
        show_filler: bool,
        show_lead: bool,
        rev: LiveRev,
        tick: Rc<Cell<u32>>,
        seen: [Rc<Cell<u32>>; COUNT],
    }

    fn bar(s: &State, idx: usize) -> El {
        let (tick, seen) = (s.tick.clone(), s.seen[idx].clone());
        el().key(format!("bar-{idx}")).size(60.0, 16.0).shape_with_live(&s.rev, move |_, _, sh| {
            let v = tick.get();
            seen.set(v);
            sh.rect([0.0, 0.0, 2.0 + (v % 40) as f32, 16.0], BAR_A)
        })
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let filler = s.show_filler.then(|| {
            col().key("filler").children((0..800).map(|i| el().key(format!("f-{i}")).h(1.0)))
        });
        let keep = col().key("keep").children((0..200).map(|i| el().key(format!("k-{i}")).h(1.0)));
        let hover = el().key("hover").absolute(280.0, 0.0).size(100.0, 200.0).hover_fill(BAR_B);
        col()
            .w_full()
            .h_full()
            .children(s.show_lead.then(|| bar(s, 0)))
            .children(filler)
            .child(keep)
            .children((1..COUNT).map(|i| bar(s, i)))
            .child(hover)
    }

    let make = |copies: bool| {
        let mut rt = Runtime::new(
            State {
                show_filler: true,
                show_lead: false,
                rev: LiveRev::new(),
                tick: Rc::new(Cell::new(0)),
                seen: std::array::from_fn(|_| Rc::new(Cell::new(0))),
            },
            view,
            (400.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.set_paint_keep_copies(copies);
        rt
    };

    let mut verify_rt = make(false);
    let mut copy_rt = make(true);
    let mut compacted = false;

    for round in 0u32..8 {
        let lead = round % 2 == 1;
        for rt in [&mut verify_rt, &mut copy_rt] {
            rt.update(|s, _| {
                s.show_filler = true;
                s.show_lead = lead;
            });
            rt.frame(1.0 / 60.0);
        }
        let cap_before = verify_rt.core().tree.slot_cap();
        for rt in [&mut verify_rt, &mut copy_rt] {
            rt.update(|s, tx| {
                s.show_filler = false;
                tx.instant();
            });
            rt.frame(1.0 / 60.0);
            let vs = &rt.core().tree.versioned_shape_nodes;
            assert!(
                vs.windows(2).all(|w| w[0] < w[1]),
                "round {round}: versioned_shape_nodes must stay strictly sorted after remap: {vs:?}"
            );
        }
        compacted |= verify_rt.core().tree.slot_cap() < cap_before;

        for step in 1u32..=12 {
            let tick = round * 100 + step;
            let px = if step % 6 < 3 { 320.0 } else { 80.0 };
            for rt in [&mut verify_rt, &mut copy_rt] {
                rt.state.tick.set(tick);
                rt.state.rev.bump();
                rt.pointer_move(px, 80.0);
                rt.frame(1.0 / 60.0);
            }
            for i in usize::from(!lead)..COUNT {
                assert_eq!(
                    copy_rt.state.seen[i].get(),
                    tick,
                    "round {round} step {step}: bar {i} stayed stale in paint-keep copy mode"
                );
            }
            assert_eq!(verify_rt.paint_keep_mismatches(), 0, "round {round} step {step}");
            assert_bit_identical(&copy_rt, &verify_rt, &format!("round {round} step {step}"));
        }
    }
    assert!(compacted, "expected removing 800 filler rows to trigger slot compaction");
}