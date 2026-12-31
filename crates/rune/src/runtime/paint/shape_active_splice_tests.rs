#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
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
    Pixels, Runtime, ScrollSpec, Shape, TextEdit, TextStyle,
    Tx, canvas_live, canvas_with_live, col, el, row, text, text_input,
};

const BG: Color = Color { r: 0.1, g: 0.12, b: 0.16, a: 1.0 };
const BAR_A: Color = Color { r: 0.2, g: 0.75, b: 0.45, a: 1.0 };
const BAR_B: Color = Color { r: 0.9, g: 0.35, b: 0.2, a: 1.0 };
const SIBLING: Color = Color { r: 0.16, g: 0.2, b: 0.28, a: 1.0 };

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
    assert_eq!(actual.core().tree.live_len(), expected.core().tree.live_len(), "{label}: live node count differs");
    for (idx, ((sa, _), (sb, _))) in actual.core().tree.walk_nodes().zip(expected.core().tree.walk_nodes()).enumerate() {
        assert_eq!(
            actual.core().paint.drawn[sa],
            expected.core().paint.drawn[sb],
            "{label}: drawn rect[{idx}] differs (slots {sa} vs {sb})",
        );
    }
}

#[test]
fn active_shape_only_splice_skips_build_for_fixed_len_live_shape_and_live_rev_with_bit_parity() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    #[cfg(target_pointer_width = "64")]
    assert!(std::mem::size_of::<Node>() <= 104);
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
    let total_nodes = rt.core().tree.live_len() as u32;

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
        assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, u64::from(phase));
        assert_eq!(rt.core().paint.fast.or_init().idle_build_skips, 0);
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
    assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, 4);
    assert!(!rt.core().has_dirty_active_shape());
    assert!(rt.core().has_dirty_passive_shape(), "passive shape must remain held");
    assert_bit_identical(&rt, &make_fresh(next_ls.clone(), 3, 0), "Hold active splice keeps passive held");
    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert!(rt.core().paint.fast.or_init().last_repaint_spliced);
    assert_bit_identical(&rt, &make_fresh(next_ls.clone(), 3, 1), "after quiet promotion of held passive shape");

    // 3. In Live mode with a dirty passive shape alongside an active update, fail closed to full build().
    passive_rev.set(2);
    let next_ls5 = fixed_bars(5, 4, 180.0, 28.0, BAR_A, Shape::new());
    assert!(ls.set(next_ls5.clone()));
    let build_before_live_passive = rt.core().tree.build_gen;
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(rt.core().tree.build_gen, build_before_live_passive + 1, "Live mode dirty passive must fail closed");
    assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, 4);
    assert_bit_identical(&rt, &make_fresh(next_ls5, 3, 2), "Live fallback with dirty passive");

    // 4. Variable-length active update (4 -> 6 bars) splices in place with bit parity.
    let grown_ls = fixed_bars(6, 6, 180.0, 28.0, BAR_A, Shape::new());
    assert!(ls.set(grown_ls.clone()));
    let build_before_varlen = rt.core().tree.build_gen;
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(rt.core().tree.build_gen, build_before_varlen, "length delta should splice in place");
    assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, 5);
    assert_bit_identical(&rt, &make_fresh(grown_ls, 3, 2), "variable-length active splice");

    // 5. Subsequent PaintKeep strict_check verifies zero bookkeeping drift after splices.
    #[cfg(debug_assertions)]
    {
        rt.core_mut().paint.keep.or_insert().strict_check = true;
        rt.core_mut().invalidate();
        assert!(!rt.frame(1.0 / 60.0));
        assert_eq!(rt.core().paint.keep.or_init().check_mismatches, 0);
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
    assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, 1);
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
    assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, 2);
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
        assert_eq!(rt.core().paint.keep.or_init().check_mismatches, 0);
    }
    writer.join().unwrap();
    for _ in 0..4 {
        if rt.core().rests() && !rt.core().has_dirty_active_shape() {
            break;
        }
        rt.frame(1.0 / 120.0);
        #[cfg(debug_assertions)]
        assert_eq!(rt.core().paint.keep.or_init().check_mismatches, 0);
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
            .hover(BAR_B)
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
    assert!(rt.core().paint.fast.or_init().idle_stamp.is_some());

    // Baseline: shape-only update splices cleanly without full build().
    let b0 = rt.core().tree.build_gen;
    assert!(ls.set(fixed_bars(1, 3, 160.0, 24.0, BAR_A, Shape::new())));
    assert!(!rt.frame(0.016));
    assert_eq!(rt.core().tree.build_gen, b0, "baseline active shape must splice");
    assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, 1);

    // 1. Simultaneous Pixels update -> fails closed to full build().
    assert!(ls.set(fixed_bars(2, 3, 160.0, 24.0, BAR_A, Shape::new())));
    px.set(8, 8, [0, 255, 0, 255].repeat(64));
    assert!(!rt.frame(0.016));
    assert_eq!(rt.core().tree.build_gen, b0 + 1, "simultaneous Pixels must fail closed");
    assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, 1);
    assert!(rt.core().images.all_shown_current());

    // 2. Simultaneous Live<f32> opacity update -> fails closed to full build().
    let b1 = rt.core().tree.build_gen;
    assert!(ls.set(fixed_bars(3, 3, 160.0, 24.0, BAR_A, Shape::new())));
    assert!(op.set(0.4));
    assert!(!rt.frame(0.016));
    assert_eq!(rt.core().tree.build_gen, b1 + 1, "simultaneous Live opacity must fail closed");
    assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, 1);

    // 3. Simultaneous Live<f32> size update -> fails closed to full build().
    let b2 = rt.core().tree.build_gen;
    assert!(ls.set(fixed_bars(4, 3, 160.0, 24.0, BAR_A, Shape::new())));
    assert!(lw.set(64.0));
    assert!(!rt.frame(0.016));
    assert_eq!(rt.core().tree.build_gen, b2 + 1, "simultaneous Live width must fail closed");
    assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, 1);

    // 4. Simultaneous LiveText update -> fails closed to full build().
    let b3 = rt.core().tree.build_gen;
    assert!(ls.set(fixed_bars(5, 3, 160.0, 24.0, BAR_A, Shape::new())));
    assert!(lt.set("updated"));
    assert!(!rt.frame(0.016));
    assert_eq!(rt.core().tree.build_gen, b3 + 1, "simultaneous LiveText must fail closed");
    assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, 1);

    // 5. Simultaneous IME Preedit -> fails closed to full build().
    let b4 = rt.core().tree.build_gen;
    assert!(ls.set(fixed_bars(6, 3, 160.0, 24.0, BAR_A, Shape::new())));
    rt.ime(Ime::Preedit("ni".to_string(), Some((0, 2)), Vec::new()));
    rt.frame(0.016);
    assert!(rt.core().tree.build_gen > b4, "simultaneous IME must fail closed");
    assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, 1);
    rt.ime(Ime::Preedit(String::new(), None, Vec::new()));
    rt.frame(0.016);

    // 6. Simultaneous pointer move -> fails closed to full build().
    let b5 = rt.core().tree.build_gen;
    assert!(ls.set(fixed_bars(7, 3, 160.0, 24.0, BAR_A, Shape::new())));
    rt.pointer_move(40.0, 20.0);
    rt.frame(0.016);
    assert!(rt.core().tree.build_gen > b5, "simultaneous pointer move must fail closed");
    assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, 1);
}

#[test]
fn guard2_reorder_clipped_raised_retained_cached_transformed_scroll_and_flight() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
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
        let splices_before = rt.core().paint.fast.or_init().active_shape_splices;
        assert!(ls_vis.set(vis_p.clone()));
        assert!(ls_off.set(off_p.clone()));
        rt.update(|st, tx| {
            tx.instant();
            st.swapped = swapped;
            st.show_extra = show_extra;
        });
        assert!(!rt.frame(0.016));
        assert_eq!(rt.core().tree.build_gen, before + 1);
        assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, splices_before);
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
    enum Hazard { Raised, Cached, Rotated, Opacity, Blurred }
    for hazard in [Hazard::Raised, Hazard::Cached, Hazard::Rotated, Hazard::Opacity, Hazard::Blurred] {
        struct HzSt { ls: LiveShape, hazard: Hazard }
        fn hz_view(st: &HzSt, _: &mut Cx<HzSt>) -> El {
            let leaf = canvas_live(&st.ls).key("hz").size(120.0, 24.0);
            let wrapped = match st.hazard {
                Hazard::Raised => leaf.raise(),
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
            let cid = hrt.core().tree.iter_nodes().find(|n| n.key.as_deref() == Some("cache")).unwrap().id;
            let sig = hrt.core().paint.node_caches.or_init()[&cid].signature;
            hrt.core_mut().text.atlas.resident_caches.insert(cid.0, sig);
            (cid, sig)
        });
        let b_before = hrt.core().tree.build_gen;
        let next = fixed_bars(1, 3, 120.0, 24.0, BAR_A, Shape::new());
        assert!(ls.set(next.clone()));
        hrt.frame(0.016);
        assert_eq!(hrt.core().paint.fast.or_init().active_shape_splices, 0, "hazard must fail closed");
        assert!(hrt.core().tree.build_gen > b_before, "hazard must run full build()");
        if let Some((cid, sig0)) = cache_sig0 {
            assert_ne!(hrt.core().paint.node_caches.or_init()[&cid].signature, sig0, "El::cache must invalidate");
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
        assert_eq!(srt.core().paint.fast.or_init().active_shape_splices, 0);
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
        assert_eq!(scrt.core().paint.fast.or_init().active_shape_splices, 1);

        assert!(ls.set(fixed_bars(2, 3, 140.0, 24.0, BAR_A, Shape::new())));
        scrt.wheel(70.0, 25.0, -30.0);
        scrt.frame(0.016);
        assert!(scrt.core().tree.build_gen > b0, "scroll wheel must fail closed to full build()");
        assert_eq!(scrt.core().paint.fast.or_init().active_shape_splices, 1);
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
        let splices_before = flrt.core().paint.fast.or_init().active_shape_splices;
        assert!(ls.set(fixed_bars(1, 3, 160.0, 24.0, BAR_A, Shape::new())));
        flrt.frame(1.0 / 120.0);
        assert!(flrt.core().tree.build_gen > b_before, "active text flight must fail closed");
        assert_eq!(flrt.core().paint.fast.or_init().active_shape_splices, splices_before);
    }
}

#[test]
fn clipped_static_shader_allows_idle_skip_while_orphan_draw_fails_closed() {
    const WGSL: &str = "@fragment fn fs() -> @location(0) vec4<f32> { return vec4(1.0); }";

    fn dual_view(show_visible: &bool, _: &mut Cx<bool>) -> El {
        let mut root = col().key("root").size(160.0, 60.0).fill(BG).child(
            el().key("zero-shader")
                .size(0.0, 0.0)
                .fill(BAR_B)
                .shader(crate::ElementShader::new(crate::ShaderSpec::new(WGSL))),
        );
        if *show_visible {
            root = root.child(
                el().key("vis-shader")
                    .size(80.0, 24.0)
                    .fill(BAR_A)
                    .shader(crate::ElementShader::new(crate::ShaderSpec::new(WGSL))),
            );
        }
        root
    }

    // Two mounted static shaders where one is zero-size still allow idle skip for the visible one.
    let mut rt = Runtime::new(true, dual_view, (160.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.core().element_shaders().len(), 1);
    assert!(rt.core().paint.fast.or_init().idle_stamp.is_some());
    let b0 = rt.core().tree.build_gen;
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().tree.build_gen, b0, "owned visible static shader must skip full build");
    assert_eq!(rt.core().paint.fast.or_init().idle_build_skips, 1);

    // One zero-size static shader + one orphan synthetic draw (matching count 1 == 1) must fail closed.
    let mut orphan_rt = Runtime::new(false, dual_view, (160.0, 60.0), Env::new(true, 1.0));
    orphan_rt.frame(0.0);
    assert!(orphan_rt.core().element_shaders().is_empty());
    assert!(orphan_rt.core().paint.fast.or_init().idle_stamp.is_some());
    let tail_idx = (orphan_rt.core().instances.len() - 1) as u32;
    let fake_shader = crate::render::ElementShaderDraw::new(
        tail_idx,
        crate::ShaderSpec::new(WGSL),
        [10.0, 10.0],
        [0.0, 0.0, 10.0, 10.0],
        1.0,
        0.0,
        [[0.0; 4]; 16],
        0,
    );
    orphan_rt.core_mut().paint.push_element_shader_for_test(fake_shader);
    let b1 = orphan_rt.core().tree.build_gen;
    orphan_rt.frame(1.0 / 60.0);
    assert_eq!(orphan_rt.core().tree.build_gen, b1 + 1, "orphan shader draw must fail closed");
    assert_eq!(orphan_rt.core().paint.fast.or_init().idle_build_skips, 0);
}

fn turned_live_bars(phase: usize, count: usize, w: f32, h: f32, mut sh: Shape) -> Shape {
    let tint = Color { r: 0.25, g: 0.63, b: 1.0, a: 0.6 };
    for k in 0..count {
        let x = ((phase as f32 * 7.0 + k as f32 * (w / 4.0)) % (w + 16.0)) - 8.0;
        let y = -3.0 + (k as f32) * 2.5;
        sh = sh.rounded_rect([x, y, 22.0, h], 4.0, tint);
    }
    sh
}

#[test]
fn active_splice_under_turned_ancestor_matches_fresh_and_keeps_rec_unkept() {
    #[derive(Clone, Copy)]
    enum Variant {
        Single,
        Nested,
        ClippedRounded,
    }

    struct St {
        rev: LiveRev,
        step: Rc<Cell<(usize, usize)>>,
        variant: Variant,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let step = Rc::clone(&st.step);
        let leaf = canvas_with_live(&st.rev, move |[w, h], _, sh| {
            let (phase, count) = step.get();
            turned_live_bars(phase, count, w, h, sh)
        })
        .key("live")
        .size(100.0, 24.0);
        let panel = col()
            .key("turned")
            .size(140.0, 64.0)
            .fill(SIBLING)
            .rotate(0.3)
            .child(el().key("lead").size(40.0, 10.0).fill(BAR_A))
            .child(leaf)
            .child(el().key("trail").size(50.0, 12.0).fill(BAR_B));
        let wrapped = match st.variant {
            Variant::Single => panel,
            Variant::Nested => col().key("outer-turn").size(160.0, 80.0).rotate(-0.15).child(panel),
            Variant::ClippedRounded => col().key("round").size(150.0, 72.0).clip_rounded(8.0).child(panel),
        };
        col()
            .key("root")
            .size(240.0, 160.0)
            .fill(BG)
            .child(el().key("before").size(60.0, 16.0).fill(BAR_A))
            .child(wrapped)
            .child(el().key("after").size(60.0, 16.0).fill(BAR_B))
    }

    let make = |variant: Variant, scale: f32, init: (usize, usize)| {
        let rev = LiveRev::new();
        let step = Rc::new(Cell::new(init));
        let mut rt = Runtime::new(
            St { rev: rev.clone(), step: Rc::clone(&step), variant },
            view,
            (240.0, 160.0),
            Env::new(true, scale),
        );
        rt.core_mut().track_marks = true;
        rt.frame(0.0);
        (rt, rev, step)
    };

    for (variant, label) in [
        (Variant::Single, "single"),
        (Variant::Nested, "nested"),
        (Variant::ClippedRounded, "clipped_rounded"),
    ] {
        for scale in [1.0f32, 2.0] {
            let (mut rt, rev, step) = make(variant, scale, (0, 3));
            let live_id = rt.core().tree.iter_nodes().find(|n| n.key.as_deref() == Some("live")).unwrap().id;
            let live_idx = rt.core().tree.slot_of_id(live_id).unwrap();
            let slot0 = rt.core().paint.fast.or_init().shape_slots[&live_id];
            assert!(slot0.painted, "{label}@{scale}: live shape must be painted");
            assert!(slot0.in_open_layer, "{label}@{scale}: live shape must be in open layer");
            assert!(slot0.turned_splice_ok, "{label}@{scale}: turned_splice_ok must be set");
            assert!(!rt.core().paint.keep.or_init().recs[live_idx].keep(), "{label}@{scale}: rec.keep must stay false");

            let rec0 = rt.core().paint.keep.or_init().recs[live_idx];
            let (lo, hi) = rt.core().outer_layer_bounds_for_node(
                live_idx,
                (rec0.inst_start + slot0.rel_inst[0]) as usize,
                (rec0.inst_start + slot0.rel_inst[1]) as usize,
            );
            assert_eq!(rt.core().instances[lo].kind(), Some(crate::render::Kind::Layer), "{label}@{scale}: outer lo");
            assert_eq!(rt.core().instances[hi - 1].kind(), Some(crate::render::Kind::LayerEnd), "{label}@{scale}: outer hi");

            let b0 = rt.core().tree.build_gen;
            for (idx, next) in [(1, 3), (2, 5), (3, 2), (4, 6), (5, 4)].into_iter().enumerate() {
                step.set(next);
                rev.bump();
                assert!(!rt.frame(1.0 / 60.0));
                assert_eq!(rt.core().tree.build_gen, b0, "{label}@{scale} step {next:?}: must splice without build()");
                assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, (idx + 1) as u64);
                assert!(!rt.core().paint.keep.or_init().recs[live_idx].keep(), "{label}@{scale}: rec.keep must remain false");
                let (fresh, _, _) = make(variant, scale, next);
                assert_bit_identical(&rt, &fresh, &format!("{label}@{scale} step {next:?}"));
            }

            // Dropping to 1 primitive inside an open layer fails closed to full build().
            let splices_before = rt.core().paint.fast.or_init().active_shape_splices;
            step.set((6, 1));
            rev.bump();
            assert!(!rt.frame(1.0 / 60.0));
            assert_eq!(rt.core().tree.build_gen, b0 + 1, "{label}@{scale}: 4->1 must fail closed");
            assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, splices_before);
            let (fresh, _, _) = make(variant, scale, (6, 1));
            assert_bit_identical(&rt, &fresh, &format!("{label}@{scale} 4->1 fallback"));
        }
    }
}

#[test]
fn active_splice_under_turned_ancestor_fails_closed_on_hazards() {
    #[derive(Clone, Copy)]
    enum Hazard {
        SelfRotatedFilled,
        FoldedInnerOpacitySingle,
        FoldedInnerOpacityDisjoint,
        TurnedAndBlurred,
        TurnedAndCached,
    }

    struct St {
        ls: LiveShape,
        hazard: Hazard,
        angle: f32,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let leaf = canvas_live(&st.ls).key("live").size(100.0, 24.0);
        let wrapped = match st.hazard {
            Hazard::SelfRotatedFilled => leaf.fill(SIBLING).rotate(st.angle),
            Hazard::FoldedInnerOpacitySingle | Hazard::FoldedInnerOpacityDisjoint => col()
                .key("turned")
                .size(140.0, 60.0)
                .fill(SIBLING)
                .rotate(st.angle)
                .child(col().key("inner-op").size(100.0, 24.0).opacity(0.6).child(leaf)),
            Hazard::TurnedAndBlurred => col()
                .key("turned")
                .size(140.0, 60.0)
                .fill(SIBLING)
                .rotate(st.angle)
                .blur(2.0)
                .child(leaf),
            Hazard::TurnedAndCached => col()
                .key("turned")
                .size(140.0, 60.0)
                .fill(SIBLING)
                .rotate(st.angle)
                .cache()
                .child(leaf),
        };
        col().key("root").size(220.0, 120.0).fill(BG).child(wrapped)
    }

    let disjoint_pair = |dx: f32| {
        Shape::new()
            .rect([2.0 + dx, 2.0, 12.0, 16.0], BAR_A)
            .rect([60.0 + dx, 2.0, 12.0, 16.0], BAR_B)
    };

    for (hazard, label) in [
        (Hazard::SelfRotatedFilled, "self_rotated_filled"),
        (Hazard::FoldedInnerOpacitySingle, "folded_inner_single"),
        (Hazard::FoldedInnerOpacityDisjoint, "folded_inner_disjoint"),
        (Hazard::TurnedAndBlurred, "turned_blurred"),
        (Hazard::TurnedAndCached, "turned_cached"),
    ] {
        let (init, next) = match hazard {
            Hazard::FoldedInnerOpacitySingle => (
                Shape::new().rect([2.0, 2.0, 20.0, 16.0], BAR_A),
                Shape::new().rect([10.0, 2.0, 24.0, 16.0], BAR_B),
            ),
            Hazard::FoldedInnerOpacityDisjoint => (disjoint_pair(0.0), disjoint_pair(6.0)),
            _ => (
                fixed_bars(0, 3, 100.0, 24.0, BAR_A, Shape::new()),
                fixed_bars(1, 3, 100.0, 24.0, BAR_A, Shape::new()),
            ),
        };
        let ls = LiveShape::new(init);
        let mut rt = Runtime::new(St { ls: ls.clone(), hazard, angle: 0.25 }, view, (220.0, 120.0), Env::new(true, 1.0));
        rt.core_mut().track_marks = true;
        rt.frame(0.0);
        if matches!(hazard, Hazard::FoldedInnerOpacitySingle | Hazard::FoldedInnerOpacityDisjoint) {
            let live_id = rt.core().tree.iter_nodes().find(|n| n.key.as_deref() == Some("live")).unwrap().id;
            let slot = rt.core().paint.fast.or_init().shape_slots[&live_id];
            assert!(!slot.turned_splice_ok, "{label}: folded inner layer must clear turned_splice_ok");
        }
        let b0 = rt.core().tree.build_gen;
        assert!(ls.set(next.clone()));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, 0, "{label}: must fail closed");
        assert!(rt.core().tree.build_gen > b0, "{label}: must run full build()");
        let mut fresh = Runtime::new(St { ls: LiveShape::new(next), hazard, angle: 0.25 }, view, (220.0, 120.0), Env::new(true, 1.0));
        fresh.core_mut().track_marks = true;
        fresh.frame(0.0);
        assert_bit_identical(&rt, &fresh, label);
    }

    // Changing the turned ancestor's angle alongside a live shape bump must rebuild in full.
    struct AngSt { ls: LiveShape, angle: f32 }
    fn ang_view(st: &AngSt, _: &mut Cx<AngSt>) -> El {
        col().key("root").size(220.0, 120.0).fill(BG).child(
            col().key("turned").size(140.0, 60.0).fill(SIBLING).rotate(st.angle)
                .child(canvas_live(&st.ls).key("live").size(100.0, 24.0)),
        )
    }
    let ls = LiveShape::new(fixed_bars(0, 3, 100.0, 24.0, BAR_A, Shape::new()));
    let mut rt = Runtime::new(AngSt { ls: ls.clone(), angle: 0.2 }, ang_view, (220.0, 120.0), Env::new(true, 1.0));
    rt.core_mut().track_marks = true;
    rt.frame(0.0);
    let b0 = rt.core().tree.build_gen;
    let next = fixed_bars(1, 3, 100.0, 24.0, BAR_A, Shape::new());
    assert!(ls.set(next.clone()));
    rt.update(|st, tx| { tx.instant(); st.angle = 0.5; });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().paint.fast.or_init().active_shape_splices, 0);
    assert!(rt.core().tree.build_gen > b0);
    let mut fresh = Runtime::new(AngSt { ls: LiveShape::new(next), angle: 0.5 }, ang_view, (220.0, 120.0), Env::new(true, 1.0));
    fresh.core_mut().track_marks = true;
    fresh.frame(0.0);
    assert_bit_identical(&rt, &fresh, "angle_change_fallback");
}
