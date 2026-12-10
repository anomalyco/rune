use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use crate::el::PassiveShapeMode;
use crate::render::Instance;
use crate::runtime::RuntimeCore;
use crate::runtime::types::Node;
use crate::window::Presented;
use crate::{
    Color, Cx, El, Env, GrowthSpec, Ime, Key, KeyEvent, Live, LiveRev, LiveShape, LiveText, Mods,
    Pixels, RetainedLayerId, RetainedLayerSpec, Runtime, ScrollSpec, Shape, TextEdit, TextStyle,
    Tx, canvas_live, canvas_with_live, col, el, row, text, text_input,
};

const BG: Color = Color { r: 0.1, g: 0.12, b: 0.16, a: 1.0 };
const BAR_A: Color = Color { r: 0.2, g: 0.75, b: 0.45, a: 1.0 };
const BAR_B: Color = Color { r: 0.9, g: 0.35, b: 0.2, a: 1.0 };
const SIBLING: Color = Color { r: 0.16, g: 0.2, b: 0.28, a: 1.0 };

fn surface_config(width: u32, height: u32) -> wgpu::SurfaceConfiguration {
    wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format: wgpu::TextureFormat::Bgra8UnormSrgb,
        width,
        height,
        present_mode: wgpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: wgpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    }
}

fn fixed_bars(phase: u32, count: usize, width: f32, height: f32, color: Color, mut shape: Shape) -> Shape {
    let step = (width / (count.max(1) as f32 + 1.0)).max(2.0);
    for k in 0..count {
        let h_frac = 0.25 + (((phase as usize + k * 3) % 7) as f32) * 0.1;
        let bh = ((height - 4.0) * h_frac).max(2.0);
        let x = k as f32 * step + 1.0;
        let y = (height - bh - 1.0).max(1.0);
        shape = shape.rect([x, y, (step * 0.65).max(2.0), bh], color);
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
    assert_eq!(actual.core().marks, expected.core().marks, "{label}: marks differ");
    assert_eq!(actual.core().surfaces.len(), expected.core().surfaces.len(), "{label}: surface count differs");
    assert_eq!(actual.core().hit.hits, expected.core().hit.hits, "{label}: hits differ");
    assert_eq!(actual.core().paint.drawn, expected.core().paint.drawn, "{label}: drawn rects differ");
}

#[test]
fn active_shape_only_splice_skips_build_for_fixed_len_live_shape_and_live_rev_with_bit_parity() {
    assert_eq!(std::mem::size_of::<El>(), 192);
    assert_eq!(std::mem::size_of::<Node>(), 192);
    assert!(std::mem::size_of::<Tx>() <= 400);

    struct St {
        ls: LiveShape,
        lr: LiveRev,
        lr_phase: Arc<AtomicU32>,
        passive_rev: Rc<Cell<u64>>,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let lr_phase = Arc::clone(&st.lr_phase);
        let p_rev = Rc::clone(&st.passive_rev);
        let p_rev_c = Rc::clone(&st.passive_rev);
        col()
            .key("root")
            .size(180.0, 120.0)
            .fill(BG)
            .clip_rounded(6.0)
            .child(el().key("sib-top").size(180.0, 16.0).fill(SIBLING))
            .child(canvas_live(&st.ls).key("ls").size(180.0, 28.0).brightness(1.1))
            .child(
                canvas_with_live(&st.lr, move |[w, h], _, sh| {
                    fixed_bars(lr_phase.load(Ordering::Acquire), 3, w, h, BAR_B, sh)
                })
                .key("lr")
                .size(180.0, 28.0),
            )
            .child(
                el().key("pr")
                    .size(180.0, 24.0)
                    .shape_with_rev(p_rev, move |[w, h], _, sh| {
                        fixed_bars(p_rev_c.get() as u32, 2, w, h, SIBLING, sh)
                    }),
            )
    }

    let make_fresh = |ls_shape: Shape, lr_val: u32, pr_val: u64| {
        let mut r = Runtime::new(
            St {
                ls: LiveShape::new(ls_shape),
                lr: LiveRev::new(),
                lr_phase: Arc::new(AtomicU32::new(lr_val)),
                passive_rev: Rc::new(Cell::new(pr_val)),
            },
            view,
            (180.0, 120.0),
            Env::new(true, 1.0),
        );
        r.core_mut().track_marks = true;
        r.frame(0.0);
        r
    };

    let ls = LiveShape::new(fixed_bars(0, 4, 180.0, 28.0, BAR_A, Shape::new()));
    let lr = LiveRev::new();
    let lr_phase = Arc::new(AtomicU32::new(0));
    let passive_rev = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        St { ls: ls.clone(), lr: lr.clone(), lr_phase: Arc::clone(&lr_phase), passive_rev: Rc::clone(&passive_rev) },
        view,
        (180.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().track_marks = true;
    rt.frame(0.0);

    let cfg = surface_config(180, 120);
    let mut presented = None;
    Presented::record(&mut presented, &rt, &cfg, false);
    let build0 = rt.core().tree.build_gen;
    let total_nodes = rt.core().tree.nodes.len() as u32;

    // 1. Consecutive fixed-length LiveShape + LiveRev updates splice in place without full build().
    for phase in 1..=3u32 {
        let paints_before = rt.core().paint_count();
        let next_ls = fixed_bars(phase, 4, 180.0, 28.0, BAR_A, Shape::new());
        assert!(ls.set(next_ls.clone()));
        lr_phase.store(phase, Ordering::Release);
        assert_eq!(lr.bump(), u64::from(phase));
        assert!(!rt.frame(1.0 / 60.0));
        assert_eq!(rt.core().tree.build_gen, build0, "phase={phase}: active splice must skip build()");
        assert_eq!(rt.core().paint_count(), paints_before + 1, "phase={phase}: splice must advance paint_count");
        assert_eq!(rt.core().paint.fast.active_shape_splices, u64::from(phase));
        assert_eq!(rt.core().paint.fast.idle_build_skips, 0);
        assert_eq!(rt.core().cache_counts().paint_hits + rt.core().cache_counts().paint_misses, total_nodes);
        assert_eq!(rt.core().cache_counts().paint_misses, 2);
        assert!(!presented.as_ref().unwrap().unchanged(&rt, &cfg, false, None));
        assert_bit_identical(&rt, &make_fresh(next_ls, phase, 0), &format!("active splice phase={phase}"));
        Presented::record(&mut presented, &rt, &cfg, false);
    }

    // 2. In Hold mode with a dirty passive shape, active splice updates active shape while holding passive.
    passive_rev.set(1);
    let next_ls = fixed_bars(4, 4, 180.0, 28.0, BAR_A, Shape::new());
    assert!(ls.set(next_ls.clone()));
    RuntimeCore::with_passive_shape_mode_in(&mut rt, Runtime::core_mut, PassiveShapeMode::Hold, |r| {
        assert!(!r.frame(1.0 / 60.0));
    });
    assert_eq!(rt.core().tree.build_gen, build0, "Hold active splice must skip build()");
    assert_eq!(rt.core().paint.fast.active_shape_splices, 4);
    assert!(!rt.core().has_dirty_active_shape());
    assert!(rt.core().has_dirty_passive_shape(), "passive shape must remain held");
    assert_bit_identical(&rt, &make_fresh(next_ls.clone(), 3, 0), "Hold active splice keeps passive held");
    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert!(rt.core().paint.fast.last_repaint_spliced);
    assert_bit_identical(&rt, &make_fresh(next_ls.clone(), 3, 1), "after quiet promotion of held passive shape");

    // 3. In Live mode with a dirty passive shape alongside an active update, fail closed to full build().
    passive_rev.set(2);
    let next_ls5 = fixed_bars(5, 4, 180.0, 28.0, BAR_A, Shape::new());
    assert!(ls.set(next_ls5.clone()));
    let build_before_live_passive = rt.core().tree.build_gen;
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(rt.core().tree.build_gen, build_before_live_passive + 1, "Live mode dirty passive must fail closed");
    assert_eq!(rt.core().paint.fast.active_shape_splices, 4);
    assert_bit_identical(&rt, &make_fresh(next_ls5, 3, 2), "Live fallback with dirty passive");

    // 4. Variable-length active update (4 -> 6 bars) fails closed BEFORE mutating anything.
    let grown_ls = fixed_bars(6, 6, 180.0, 28.0, BAR_A, Shape::new());
    assert!(ls.set(grown_ls.clone()));
    let build_before_varlen = rt.core().tree.build_gen;
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(rt.core().tree.build_gen, build_before_varlen + 1, "length delta must fail closed");
    assert_eq!(rt.core().paint.fast.active_shape_splices, 4);
    assert_bit_identical(&rt, &make_fresh(grown_ls, 3, 2), "variable-length fallback");

    // 5. Subsequent PaintKeep strict_check verifies zero bookkeeping drift after splices.
    #[cfg(debug_assertions)]
    {
        rt.core_mut().paint.keep.strict_check = true;
        rt.core_mut().invalidate();
        assert!(!rt.frame(1.0 / 60.0));
        assert_eq!(rt.core().paint.keep.check_mismatches, 0);
    }
}

#[test]
fn guard1_concurrent_rev_bump_and_shape_replacement_triggers_race_rewake_with_zero_swallowed_rev() {
    struct St {
        ls: LiveShape,
        lr: LiveRev,
        lr_phase: Arc<AtomicU32>,
        ls_race: LiveShape,
        lr_race: LiveRev,
        wake_race: Arc<std::sync::Mutex<Option<Arc<crate::live::Wake>>>>,
        woke: Arc<AtomicUsize>,
        woke_after_drain: Arc<AtomicUsize>,
        raced: Arc<AtomicBool>,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let lr_phase = Arc::clone(&st.lr_phase);
        let ls_race = st.ls_race.clone();
        let lr_race = st.lr_race.clone();
        let wake_race = Arc::clone(&st.wake_race);
        let woke = Arc::clone(&st.woke);
        let woke_after_drain = Arc::clone(&st.woke_after_drain);
        let raced = Arc::clone(&st.raced);
        col()
            .key("root")
            .size(160.0, 80.0)
            .fill(BG)
            .child(canvas_live(&st.ls).key("ls").size(160.0, 32.0))
            .child(
                canvas_with_live(&st.lr, move |[w, h], _, sh| {
                    let phase = lr_phase.load(Ordering::Acquire);
                    let out = fixed_bars(phase, 3, w, h, BAR_B, sh);
                    if phase == 1 && !raced.swap(true, Ordering::AcqRel) {
                        // Simulate concurrent LiveShape replacement + LiveRev bump between
                        // snapshot/resolve and publish, AND clear the wake atomic so ONLY the
                        // post-publish race re-wake can re-arm Wake::PENDING and wake the host.
                        assert!(ls_race.set(fixed_bars(2, 3, w, h, BAR_A, Shape::new())));
                        lr_phase.store(2, Ordering::Release);
                        assert_eq!(lr_race.bump(), 2);
                        if let Some(wk) = wake_race.lock().unwrap().as_ref() {
                            assert!(wk.take_visible());
                        }
                        woke_after_drain.store(woke.load(Ordering::SeqCst), Ordering::Release);
                    }
                    out
                })
                .key("lr")
                .size(160.0, 32.0),
            )
    }

    let make_fresh = |ls_phase: u32, lr_val: u32| {
        let ls = LiveShape::new(fixed_bars(ls_phase, 3, 160.0, 32.0, BAR_A, Shape::new()));
        let lr = LiveRev::new();
        let mut r = Runtime::new(
            St {
                ls: ls.clone(),
                lr: lr.clone(),
                lr_phase: Arc::new(AtomicU32::new(lr_val)),
                ls_race: ls,
                lr_race: lr,
                wake_race: Arc::new(std::sync::Mutex::new(None)),
                woke: Arc::new(AtomicUsize::new(0)),
                woke_after_drain: Arc::new(AtomicUsize::new(0)),
                raced: Arc::new(AtomicBool::new(true)),
            },
            view,
            (160.0, 80.0),
            Env::new(true, 1.0),
        );
        r.frame(0.0);
        r
    };

    let ls = LiveShape::new(fixed_bars(0, 3, 160.0, 32.0, BAR_A, Shape::new()));
    let lr = LiveRev::new();
    let lr_phase = Arc::new(AtomicU32::new(0));
    let wake_race = Arc::new(std::sync::Mutex::new(None));
    let woke = Arc::new(AtomicUsize::new(0));
    let woke_after_drain = Arc::new(AtomicUsize::new(0));
    let raced = Arc::new(AtomicBool::new(false));
    let mut rt = Runtime::new(
        St {
            ls: ls.clone(),
            lr: lr.clone(),
            lr_phase: Arc::clone(&lr_phase),
            ls_race: ls.clone(),
            lr_race: lr.clone(),
            wake_race: Arc::clone(&wake_race),
            woke: Arc::clone(&woke),
            woke_after_drain: Arc::clone(&woke_after_drain),
            raced: Arc::clone(&raced),
        },
        view,
        (160.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.set_live_waker({
        let woke = Arc::clone(&woke);
        Arc::new(move || {
            woke.fetch_add(1, Ordering::SeqCst);
        })
    });
    *wake_race.lock().unwrap() = Some(rt.core().live_wake().clone());
    rt.frame(0.0);
    let build0 = rt.core().tree.build_gen;

    // Trigger rev 1 on both ls and lr; during resolve, both concurrently jump to rev 2 and clear wake.
    assert!(ls.set(fixed_bars(1, 3, 160.0, 32.0, BAR_A, Shape::new())));
    lr_phase.store(1, Ordering::Release);
    assert_eq!(lr.bump(), 1);
    assert!(!rt.frame(1.0 / 60.0));
    assert!(raced.load(Ordering::Acquire), "mid-splice race hook must have fired");
    assert_eq!(rt.core().tree.build_gen, build0, "raced pass still spliced rev 1 cleanly");
    assert_eq!(rt.core().paint.fast.active_shape_splices, 1);
    assert_bit_identical(&rt, &make_fresh(1, 1), "raced pass emitted exact rev 1");
    assert!(rt.core().has_dirty_active_shape(), "rev 2 must NEVER be consumed without painting");
    assert!(rt.core().live_pending(), "post-publish race re-wake must arm live_pending");
    assert!(!rt.core().rests(), "runtime must NOT rest with unpainted rev 2");
    assert_eq!(
        woke.load(Ordering::SeqCst),
        woke_after_drain.load(Ordering::Acquire) + 1,
        "post-publish race re-wake must fire host waker once",
    );

    // Next frame splices rev 2 and settles to rest.
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(rt.core().tree.build_gen, build0);
    assert_eq!(rt.core().paint.fast.active_shape_splices, 2);
    assert!(!rt.core().has_dirty_active_shape());
    assert!(rt.core().rests());
    assert_bit_identical(&rt, &make_fresh(2, 2), "follow-up frame painted exact rev 2");

    // Multi-threaded concurrent stress on fixed-length sparklines: zero mismatches, final rev painted.
    let done = Arc::new(AtomicBool::new(false));
    let writer = {
        let ls = ls.clone();
        let lr = lr.clone();
        let lr_phase = Arc::clone(&lr_phase);
        let done = Arc::clone(&done);
        std::thread::spawn(move || {
            for k in 3u32..=250 {
                ls.update(|sh| fixed_bars(k, 3, 160.0, 32.0, BAR_A, sh));
                lr_phase.store(k, Ordering::Release);
                assert!(lr.bump() > 0);
            }
            done.store(true, Ordering::Release);
        })
    };
    while !done.load(Ordering::Acquire) {
        rt.frame(1.0 / 120.0);
        #[cfg(debug_assertions)]
        assert_eq!(rt.core().paint.keep.check_mismatches, 0);
    }
    writer.join().unwrap();
    for _ in 0..4 {
        if rt.core().rests() && !rt.core().has_dirty_active_shape() {
            break;
        }
        rt.frame(1.0 / 120.0);
        #[cfg(debug_assertions)]
        assert_eq!(rt.core().paint.keep.check_mismatches, 0);
    }
    assert!(rt.core().rests());
    assert!(!rt.core().has_dirty_active_shape());
    assert_bit_identical(&rt, &make_fresh(250, 250), "concurrent fixed-len writer final state");
}

#[test]
fn guard1_simultaneous_pixels_size_opacity_text_ime_and_pointer_fail_closed_to_full_build() {
    struct St {
        ls: LiveShape,
        px: Pixels,
        op: Live<f32>,
        lw: Live<f32>,
        lt: LiveText,
        field: TextEdit,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        col()
            .key("root")
            .size(220.0, 180.0)
            .fill(BG)
            .child(canvas_live(&st.ls).key("ls").size(160.0, 24.0))
            .child(el().key("px").size(16.0, 16.0).pixels(&st.px))
            .child(el().key("op").size(24.0, 16.0).fill(BAR_B).live_opacity(&st.op))
            .child(el().key("lw").size(32.0, 16.0).fill(SIBLING).live_width(&st.lw))
            .child(text("init").key("lt").size(120.0, 20.0).live_text(&st.lt))
            .child(
                text_input(&st.field, TextStyle::new(14.0, 400.0))
                    .key("inp")
                    .size(160.0, 26.0)
                    .on_edit(|s: &mut St| &mut s.field),
            )
    }

    let ls = LiveShape::new(fixed_bars(0, 3, 160.0, 24.0, BAR_A, Shape::new()));
    let px = Pixels::from_rgba(8, 8, [255, 0, 0, 255].repeat(64));
    let op = Live::new(1.0f32);
    let lw = Live::new(32.0f32);
    let lt = LiveText::new("init");
    let mut field = TextEdit::new("");
    field.focused = true;
    let mut rt = Runtime::new(
        St { ls: ls.clone(), px: px.clone(), op: op.clone(), lw: lw.clone(), lt: lt.clone(), field },
        view,
        (220.0, 180.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.core().paint.fast.idle_stamp.is_some());

    // Baseline: shape-only update splices cleanly without full build().
    let b0 = rt.core().tree.build_gen;
    assert!(ls.set(fixed_bars(1, 3, 160.0, 24.0, BAR_A, Shape::new())));
    assert!(!rt.frame(0.016));
    assert_eq!(rt.core().tree.build_gen, b0, "baseline active shape must splice");
    assert_eq!(rt.core().paint.fast.active_shape_splices, 1);

    // 1. Simultaneous Pixels update -> fails closed to full build().
    assert!(ls.set(fixed_bars(2, 3, 160.0, 24.0, BAR_A, Shape::new())));
    px.set(8, 8, [0, 255, 0, 255].repeat(64));
    assert!(!rt.frame(0.016));
    assert_eq!(rt.core().tree.build_gen, b0 + 1, "simultaneous Pixels must fail closed");
    assert_eq!(rt.core().paint.fast.active_shape_splices, 1);
    assert!(rt.core().images.all_shown_current());

    // 2. Simultaneous Live<f32> opacity update -> fails closed to full build().
    let b1 = rt.core().tree.build_gen;
    assert!(ls.set(fixed_bars(3, 3, 160.0, 24.0, BAR_A, Shape::new())));
    assert!(op.set(0.4));
    assert!(!rt.frame(0.016));
    assert_eq!(rt.core().tree.build_gen, b1 + 1, "simultaneous Live opacity must fail closed");
    assert_eq!(rt.core().paint.fast.active_shape_splices, 1);

    // 3. Simultaneous Live<f32> size update -> fails closed to full build().
    let b2 = rt.core().tree.build_gen;
    assert!(ls.set(fixed_bars(4, 3, 160.0, 24.0, BAR_A, Shape::new())));
    assert!(lw.set(64.0));
    assert!(!rt.frame(0.016));
    assert_eq!(rt.core().tree.build_gen, b2 + 1, "simultaneous Live width must fail closed");
    assert_eq!(rt.core().paint.fast.active_shape_splices, 1);

    // 4. Simultaneous LiveText update -> fails closed to full build().
    let b3 = rt.core().tree.build_gen;
    assert!(ls.set(fixed_bars(5, 3, 160.0, 24.0, BAR_A, Shape::new())));
    assert!(lt.set("updated"));
    assert!(!rt.frame(0.016));
    assert_eq!(rt.core().tree.build_gen, b3 + 1, "simultaneous LiveText must fail closed");
    assert_eq!(rt.core().paint.fast.active_shape_splices, 1);

    // 5. Simultaneous IME Preedit -> fails closed to full build().
    let b4 = rt.core().tree.build_gen;
    assert!(ls.set(fixed_bars(6, 3, 160.0, 24.0, BAR_A, Shape::new())));
    rt.ime(Ime::Preedit("ni".to_string(), Some((0, 2)), Vec::new()));
    rt.frame(0.016);
    assert!(rt.core().tree.build_gen > b4, "simultaneous IME must fail closed");
    assert_eq!(rt.core().paint.fast.active_shape_splices, 1);
    rt.ime(Ime::Preedit(String::new(), None, Vec::new()));
    rt.frame(0.016);

    // 6. Simultaneous pointer move -> fails closed to full build().
    let b5 = rt.core().tree.build_gen;
    assert!(ls.set(fixed_bars(7, 3, 160.0, 24.0, BAR_A, Shape::new())));
    rt.pointer_move(40.0, 20.0);
    rt.frame(0.016);
    assert!(rt.core().tree.build_gen > b5, "simultaneous pointer move must fail closed");
    assert_eq!(rt.core().paint.fast.active_shape_splices, 1);
}

#[test]
fn guard2_reorder_clipped_raised_retained_cached_transformed_scroll_and_flight() {
    // A. Reorder / add / remove + clipped-offscreen leaf + partially clipped leaf.
    struct TreeSt {
        ls_vis: LiveShape,
        ls_off: LiveShape,
        swapped: bool,
        show_extra: bool,
    }

    fn tree_view(st: &TreeSt, _: &mut Cx<TreeSt>) -> El {
        let a = canvas_live(&st.ls_vis).key("vis").size(120.0, 24.0);
        let b = el().key("sib").size(120.0, 16.0).fill(SIBLING);
        let mut root = col().key("root").size(160.0, 100.0).fill(BG).clip_rounded(6.0);
        root = if st.swapped { root.child(b).child(a) } else { root.child(a).child(b) };
        if st.show_extra {
            root = root.child(el().key("extra").size(120.0, 10.0).fill(BAR_B));
        }
        root.child(
            col()
                .key("clip-box")
                .size(120.0, 16.0)
                .clip_y()
                .child(el().key("push-off").size(120.0, 40.0).fill(BG))
                .child(canvas_live(&st.ls_off).key("off").size(120.0, 20.0)),
        )
    }

    let ls_vis = LiveShape::new(fixed_bars(0, 3, 120.0, 24.0, BAR_A, Shape::new()));
    let ls_off = LiveShape::new(fixed_bars(0, 2, 120.0, 20.0, BAR_B, Shape::new()));
    let mut rt = Runtime::new(
        TreeSt { ls_vis: ls_vis.clone(), ls_off: ls_off.clone(), swapped: false, show_extra: false },
        tree_view,
        (160.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().track_marks = true;
    rt.frame(0.0);

    // Clipped visible + offscreen clipped leaves splice bit-identically.
    let b0 = rt.core().tree.build_gen;
    let vis1 = fixed_bars(1, 3, 120.0, 24.0, BAR_A, Shape::new());
    let off1 = fixed_bars(1, 2, 120.0, 20.0, BAR_B, Shape::new());
    assert!(ls_vis.set(vis1.clone()));
    assert!(ls_off.set(off1.clone()));
    assert!(!rt.frame(0.016));
    assert_eq!(rt.core().tree.build_gen, b0, "clipped + offscreen fixed-len leaves splice cleanly");
    let mut fresh_clip = Runtime::new(
        TreeSt { ls_vis: LiveShape::new(vis1), ls_off: LiveShape::new(off1), swapped: false, show_extra: false },
        tree_view,
        (160.0, 100.0),
        Env::new(true, 1.0),
    );
    fresh_clip.core_mut().track_marks = true;
    fresh_clip.frame(0.0);
    assert_bit_identical(&rt, &fresh_clip, "clipped + offscreen active splice");

    // Reorder + add + remove fail closed to full build and match fresh bit-for-bit.
    for (swapped, show_extra, phase) in [(true, true, 2u32), (false, false, 3u32)] {
        let vis_p = fixed_bars(phase, 3, 120.0, 24.0, BAR_A, Shape::new());
        let off_p = fixed_bars(phase, 2, 120.0, 20.0, BAR_B, Shape::new());
        let before = rt.core().tree.build_gen;
        let splices_before = rt.core().paint.fast.active_shape_splices;
        assert!(ls_vis.set(vis_p.clone()));
        assert!(ls_off.set(off_p.clone()));
        rt.update(|st, tx| {
            tx.instant();
            st.swapped = swapped;
            st.show_extra = show_extra;
        });
        assert!(!rt.frame(0.016));
        assert_eq!(rt.core().tree.build_gen, before + 1);
        assert_eq!(rt.core().paint.fast.active_shape_splices, splices_before);
        let mut fresh = Runtime::new(
            TreeSt { ls_vis: LiveShape::new(vis_p), ls_off: LiveShape::new(off_p), swapped, show_extra },
            tree_view,
            (160.0, 100.0),
            Env::new(true, 1.0),
        );
        fresh.core_mut().track_marks = true;
        fresh.frame(0.0);
        assert_bit_identical(&rt, &fresh, &format!("reorder/add/remove swapped={swapped} extra={show_extra}"));
    }

    // B. Raised, retained, cached, rotated, opacity-isolated, blurred, and element-shader scenes
    //    must ALL fail closed to full build() and match fresh bit-for-bit.
    #[derive(Clone, Copy)]
    enum Hazard { Raised, Retained, Cached, Rotated, Opacity, Blurred }
    for hazard in [Hazard::Raised, Hazard::Retained, Hazard::Cached, Hazard::Rotated, Hazard::Opacity, Hazard::Blurred] {
        struct HzSt { ls: LiveShape, hazard: Hazard }
        fn hz_view(st: &HzSt, _: &mut Cx<HzSt>) -> El {
            let leaf = canvas_live(&st.ls).key("hz").size(120.0, 24.0);
            let wrapped = match st.hazard {
                Hazard::Raised => leaf.raise(),
                Hazard::Retained => col().key("ret").size(120.0, 24.0).child(leaf)
                    .retained_layer(RetainedLayerSpec::new(RetainedLayerId(901))),
                Hazard::Cached => col().key("cache").cache().size(120.0, 24.0).child(leaf),
                Hazard::Rotated => leaf.rotate(0.25),
                Hazard::Opacity => leaf.opacity(0.6),
                Hazard::Blurred => col().key("blur").blur(2.0).size(120.0, 24.0).child(leaf),
            };
            col().key("root").size(160.0, 60.0).fill(BG).child(wrapped)
        }
        let ls = LiveShape::new(fixed_bars(0, 3, 120.0, 24.0, BAR_A, Shape::new()));
        let mut hrt = Runtime::new(HzSt { ls: ls.clone(), hazard }, hz_view, (160.0, 60.0), Env::new(true, 1.0));
        hrt.core_mut().track_marks = true;
        hrt.frame(0.0);
        let cache_sig0 = matches!(hazard, Hazard::Cached).then(|| {
            let cid = hrt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("cache")).unwrap().id;
            let sig = hrt.core().paint.node_caches[&cid].signature;
            hrt.core_mut().text.atlas.resident_caches.insert(cid.0, sig);
            (cid, sig)
        });
        let b_before = hrt.core().tree.build_gen;
        let next = fixed_bars(1, 3, 120.0, 24.0, BAR_A, Shape::new());
        assert!(ls.set(next.clone()));
        hrt.frame(0.016);
        assert_eq!(hrt.core().paint.fast.active_shape_splices, 0, "hazard must fail closed");
        assert!(hrt.core().tree.build_gen > b_before, "hazard must run full build()");
        if let Some((cid, sig0)) = cache_sig0 {
            assert_ne!(hrt.core().paint.node_caches[&cid].signature, sig0, "El::cache must invalidate");
        }
        let mut fresh = Runtime::new(HzSt { ls: LiveShape::new(next), hazard }, hz_view, (160.0, 60.0), Env::new(true, 1.0));
        fresh.core_mut().track_marks = true;
        fresh.frame(0.0);
        assert_bit_identical(&hrt, &fresh, "hazard fallback parity");
    }

    // C. Synthetic ElementShaderDraw layer hazard fails closed to full build().
    {
        struct ShSt { ls: LiveShape }
        fn sh_view(st: &ShSt, _: &mut Cx<ShSt>) -> El {
            col().key("root").size(140.0, 40.0).fill(BG).child(canvas_live(&st.ls).key("ls").size(120.0, 24.0))
        }
        let ls = LiveShape::new(fixed_bars(0, 3, 120.0, 24.0, BAR_A, Shape::new()));
        let mut srt = Runtime::new(ShSt { ls: ls.clone() }, sh_view, (140.0, 40.0), Env::new(true, 1.0));
        srt.frame(0.0);
        let tail_idx = (srt.core().instances.len() - 1) as u32;
        let fake_shader = crate::render::ElementShaderDraw::new(
            tail_idx,
            crate::ShaderSpec::new("@fragment fn fs() -> @location(0) vec4<f32> { return vec4(1.0); }"),
            [10.0, 10.0],
            [0.0, 0.0, 10.0, 10.0],
            1.0,
            0.0,
            [[0.0; 4]; 16],
            0,
        );
        srt.core_mut().paint.push_element_shader_for_test(fake_shader);
        let b_before = srt.core().tree.build_gen;
        assert!(ls.set(fixed_bars(1, 3, 120.0, 24.0, BAR_A, Shape::new())));
        srt.frame(0.016);
        assert_eq!(srt.core().paint.fast.active_shape_splices, 0);
        assert_eq!(srt.core().tree.build_gen, b_before + 1);
    }

    // D. Simultaneous scroll fails closed to full build().
    {
        struct ScSt { ls: LiveShape }
        fn sc_view(st: &ScSt, _: &mut Cx<ScSt>) -> El {
            col()
                .key("vp")
                .size(140.0, 50.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("content")
                        .size(140.0, 160.0)
                        .child(canvas_live(&st.ls).key("ls").size(140.0, 24.0))
                        .child(el().key("tail").size(140.0, 136.0).fill(SIBLING)),
                )
        }
        let ls = LiveShape::new(fixed_bars(0, 3, 140.0, 24.0, BAR_A, Shape::new()));
        let mut scrt = Runtime::new(ScSt { ls: ls.clone() }, sc_view, (140.0, 50.0), Env::new(true, 1.0));
        scrt.frame(0.0);
        let b0 = scrt.core().tree.build_gen;
        assert!(ls.set(fixed_bars(1, 3, 140.0, 24.0, BAR_A, Shape::new())));
        scrt.frame(0.016);
        assert_eq!(scrt.core().tree.build_gen, b0, "resting scroll viewport splices shape-only");
        assert_eq!(scrt.core().paint.fast.active_shape_splices, 1);

        assert!(ls.set(fixed_bars(2, 3, 140.0, 24.0, BAR_A, Shape::new())));
        scrt.wheel(70.0, 25.0, -30.0);
        scrt.frame(0.016);
        assert!(scrt.core().tree.build_gen > b0, "scroll wheel must fail closed to full build()");
        assert_eq!(scrt.core().paint.fast.active_shape_splices, 1);
    }

    // E. Active text flight fails closed to full build().
    {
        struct FlSt { draft: TextEdit, sent: bool, ls: LiveShape }
        fn fl_view(s: &FlSt, _: &mut Cx<FlSt>) -> El {
            let mut rows = col().w_full().growth(GrowthSpec::default())
                .child(canvas_live(&s.ls).key("ls").size(160.0, 24.0));
            if s.sent {
                rows = rows.child(row().key("bubble").child(text("hello flight").key("destination")));
            }
            col()
                .size(240.0, 140.0)
                .child(col().key("scroll").w_full().grow(1.0).shrink().scroll(ScrollSpec { stick_bottom: true }).child(rows))
                .child(
                    text_input(&s.draft, TextStyle::new(14.0, 400.0))
                        .key("source")
                        .size(240.0, 36.0)
                        .on_edit(|s: &mut FlSt| &mut s.draft)
                        .on_submit(|s: &mut FlSt, tx: &mut Tx| {
                            s.sent = true;
                            s.draft.clear();
                            tx.fly_text("source", "destination");
                        }),
                )
        }
        let ls = LiveShape::new(fixed_bars(0, 3, 160.0, 24.0, BAR_A, Shape::new()));
        let mut draft = TextEdit::new("hello flight");
        draft.focused = true;
        let mut flrt = Runtime::new(FlSt { draft, sent: false, ls: ls.clone() }, fl_view, (240.0, 140.0), Env::new(true, 1.0));
        flrt.frame(0.0);
        flrt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
        flrt.frame(1.0 / 120.0);
        assert!(!flrt.core().motion.flights().is_empty(), "text flight must be active");
        let b_before = flrt.core().tree.build_gen;
        let splices_before = flrt.core().paint.fast.active_shape_splices;
        assert!(ls.set(fixed_bars(1, 3, 160.0, 24.0, BAR_A, Shape::new())));
        flrt.frame(1.0 / 120.0);
        assert!(flrt.core().tree.build_gen > b_before, "active text flight must fail closed");
        assert_eq!(flrt.core().paint.fast.active_shape_splices, splices_before);
    }
}

#[test]
fn two_windows_sharing_cloned_shape_builder_both_paint_shared_update() {
    struct WinA {
        shared_el: El,
    }
    struct WinB {
        shared_el: El,
        b_only: LiveShape,
    }

    fn view_a(st: &WinA, _: &mut Cx<WinA>) -> El {
        col().key("root-a").size(160.0, 80.0).fill(BG).child(st.shared_el.clone())
    }

    fn view_b(st: &WinB, _: &mut Cx<WinB>) -> El {
        col()
            .key("root-b")
            .size(160.0, 80.0)
            .fill(BG)
            .child(st.shared_el.clone())
            .child(canvas_live(&st.b_only).key("b-only").size(120.0, 24.0))
    }

    let make_fresh_b = |shared_sh: Shape, b_sh: Shape| {
        let shared_ls = LiveShape::new(shared_sh);
        let mut r = Runtime::new(
            WinB {
                shared_el: canvas_live(&shared_ls).key("shared").size(120.0, 24.0),
                b_only: LiveShape::new(b_sh),
            },
            view_b,
            (160.0, 80.0),
            Env::new(true, 1.0),
        );
        r.core_mut().track_marks = true;
        r.frame(0.0);
        r
    };

    let shared_ls = LiveShape::new(fixed_bars(0, 3, 120.0, 24.0, BAR_A, Shape::new()));
    let b_only_ls = LiveShape::new(fixed_bars(0, 2, 120.0, 24.0, BAR_B, Shape::new()));
    let shared_el = canvas_live(&shared_ls).key("shared").size(120.0, 24.0);

    let mut rt_a = Runtime::new(
        WinA { shared_el: shared_el.clone() },
        view_a,
        (160.0, 80.0),
        Env::new(true, 1.0),
    );
    let mut rt_b = Runtime::new(
        WinB { shared_el, b_only: b_only_ls.clone() },
        view_b,
        (160.0, 80.0),
        Env::new(true, 1.0),
    );
    rt_a.core_mut().track_marks = true;
    rt_b.core_mut().track_marks = true;
    rt_a.frame(0.0);
    rt_b.frame(0.0);

    // Confirm both windows mounted the exact same Rc<ShapeBuilder>.
    let sb_a = rt_a
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("shared"))
        .and_then(|n| n.vis.cold.get())
        .and_then(|vc| vc.shape_builder.as_ref())
        .expect("Window A shared ShapeBuilder");
    let sb_b = rt_b
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("shared"))
        .and_then(|n| n.vis.cold.get())
        .and_then(|vc| vc.shape_builder.as_ref())
        .expect("Window B shared ShapeBuilder");
    assert!(Rc::ptr_eq(sb_a, sb_b), "cloned El must share one Rc<ShapeBuilder>");

    let a_build0 = rt_a.core().tree.build_gen;
    let b_build0 = rt_b.core().tree.build_gen;

    // 1. Update shared shape AND B-only leaf; Window A paints first, advancing ShapeBuilder's
    //    last_painted_rev. Window B must STILL splice BOTH leaves and match fresh pixels.
    let shared1 = fixed_bars(1, 3, 120.0, 24.0, BAR_A, Shape::new());
    let b1 = fixed_bars(1, 2, 120.0, 24.0, BAR_B, Shape::new());
    assert!(shared_ls.set(shared1.clone()));
    assert!(b_only_ls.set(b1.clone()));

    assert!(!rt_a.frame(1.0 / 60.0));
    assert_eq!(rt_a.core().tree.build_gen, a_build0);
    assert_eq!(rt_a.core().paint.fast.active_shape_splices, 1);
    assert!(!rt_a.core().has_dirty_active_shape());

    assert!(rt_b.core().has_dirty_active_shape(), "Window B must still see shared shape dirty");
    assert!(!rt_b.frame(1.0 / 60.0));
    assert_eq!(rt_b.core().tree.build_gen, b_build0);
    assert_eq!(rt_b.core().paint.fast.active_shape_splices, 1);
    assert_eq!(rt_b.core().cache_counts().paint_misses, 2, "Window B must splice both shared and b-only");
    assert!(!rt_b.core().has_dirty_active_shape());
    assert_bit_identical(&rt_b, &make_fresh_b(shared1, b1.clone()), "Window B after Window A painted shared+private");

    // 2. Update ONLY the shared shape; Window A paints first, Window B still repaints in Hold or Live.
    let shared2 = fixed_bars(2, 3, 120.0, 24.0, BAR_A, Shape::new());
    assert!(shared_ls.set(shared2.clone()));

    assert!(!rt_a.frame(1.0 / 60.0));
    assert_eq!(rt_a.core().paint.fast.active_shape_splices, 2);
    assert!(!rt_a.core().has_dirty_active_shape());

    assert!(rt_b.core().has_dirty_active_shape(), "Window B must still see shared-only update dirty");
    RuntimeCore::with_passive_shape_mode_in(&mut rt_b, Runtime::core_mut, PassiveShapeMode::Hold, |r| {
        assert!(!r.frame(1.0 / 60.0));
    });
    assert_eq!(rt_b.core().tree.build_gen, b_build0);
    assert_eq!(rt_b.core().paint.fast.active_shape_splices, 2);
    assert_eq!(rt_b.core().cache_counts().paint_misses, 1);
    assert!(!rt_b.core().has_dirty_active_shape());
    assert_bit_identical(&rt_b, &make_fresh_b(shared2, b1), "Window B after Window A painted shared-only");
}

#[test]
fn fill_diagram_active_update_fails_closed_without_mutating_outline_store() {
    struct DiagSt {
        ls: LiveShape,
    }

    fn diag_view(st: &DiagSt, _: &mut Cx<DiagSt>) -> El {
        col().key("root").size(80.0, 80.0).fill(BG).child(canvas_live(&st.ls).key("ls").size(60.0, 60.0))
    }

    let ls = LiveShape::new(Shape::new().rect([4.0, 4.0, 20.0, 20.0], BAR_A));
    let mut rt = Runtime::new(DiagSt { ls: ls.clone() }, diag_view, (80.0, 80.0), Env::new(true, 1.0));
    rt.core_mut().text.atlas.outlines.set_support(crate::text::outline::Support::Drawn);
    rt.frame(0.0);

    // Baseline 1-rect update splices cleanly without full build().
    let b0 = rt.core().tree.build_gen;
    assert!(ls.set(Shape::new().rect([8.0, 8.0, 24.0, 24.0], BAR_A)));
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(rt.core().tree.build_gen, b0);
    assert_eq!(rt.core().paint.fast.active_shape_splices, 1);
    assert!(!rt.core().text.atlas.outlines.has_records());
    assert_eq!(rt.core().text.atlas.outlines.diagram_texels_used(), 0);
    assert!(rt.core().text.atlas.outlines.diagram_cache().is_empty());

    // Switch to a 1-instance FillDiagram: speculative splice must reject BEFORE touching OutlineStore.
    let circle = crate::shape::DiagramPathSpec::ellipse([20.0, 20.0], 18.0, 18.0);
    let diag_shape = Shape::new().fill_diagram_path(circle, BAR_B);
    let outlines_gen0 = rt.core().text.atlas.outlines.generation();
    assert!(ls.set(diag_shape.clone()));
    assert!(!rt.core_mut().try_splice_active_shapes(), "FillDiagram must reject speculative splice");
    assert!(!rt.core().text.atlas.outlines.has_records(), "rejected splice must not install outline records");
    assert_eq!(rt.core().text.atlas.outlines.diagram_texels_used(), 0, "rejected splice must not consume diagram texels");
    assert!(rt.core().text.atlas.outlines.diagram_cache().is_empty(), "rejected splice must not populate diagram cache");
    assert_eq!(rt.core().text.atlas.outlines.generation(), outlines_gen0);

    // Frame falls back to full build(), renders analytic outline, and matches a fresh window bit-for-bit.
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(rt.core().tree.build_gen, b0 + 1);
    assert_eq!(rt.core().paint.fast.active_shape_splices, 1);
    assert!(rt.core().text.atlas.outlines.has_records());

    let mut fresh = Runtime::new(DiagSt { ls: LiveShape::new(diag_shape) }, diag_view, (80.0, 80.0), Env::new(true, 1.0));
    fresh.core_mut().text.atlas.outlines.set_support(crate::text::outline::Support::Drawn);
    fresh.frame(0.0);
    assert_bit_identical(&rt, &fresh, "FillDiagram fallback full build parity");
}
