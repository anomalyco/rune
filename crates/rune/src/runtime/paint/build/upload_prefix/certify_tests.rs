//! Regression tests verifying lazy upload-prefix certification, `O(1)` skip on small/non-kept
//! frames, parent-memoized `exported_inh_exact_eq` on wide sibling trees, and bit-exact parity.

#![forbid(unsafe_code)]

use crate::render::upload::{BLOCK, same};
use crate::{Color, Cx, El, Env, LiveText, Runtime, TextStyle, col, el, row, text};

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn flat_rows(count: usize, tail: &LiveText, tail_inside_list: bool) -> El {
    let font = TextStyle::new(11.0, 400.0);
    let mut list = col().key("list").w_full().gap(1.0);
    for idx in 0..count {
        list = list.child(
            row()
                .key(format!("r-{idx}"))
                .w_full()
                .h(4.0)
                .fill(rgb(0.14, 0.16, 0.22))
                .child(
                    el().key(format!("dot-{idx}"))
                        .size(3.0, 3.0)
                        .fill(rgb(0.3, 0.7, 0.9)),
                ),
        );
    }
    let tail_el = text("seed")
        .key("tail")
        .size(160.0, 16.0)
        .font(font)
        .color(Color::WHITE)
        .live_text(tail);
    let root = col()
        .key("root")
        .w_full()
        .h_full()
        .fill(rgb(0.06, 0.07, 0.10));
    if tail_inside_list {
        root.child(list.child(tail_el))
    } else {
        root.child(list).child(tail_el)
    }
}

#[test]
fn lazy_certification_skips_headless_frames_and_caches_repeated_queries() {
    struct Scene {
        tail: LiveText,
    }
    fn view(s: &Scene, _: &mut Cx<Scene>) -> El {
        flat_rows(64, &s.tail, false)
    }

    let dt = 1.0 / 60.0;
    let mut rt = Runtime::new(
        Scene {
            tail: LiveText::new("v0"),
        },
        view,
        (320.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    rt.set_paint_keep_copies(true);

    rt.frame(0.0);
    for step in 1..=5 {
        rt.state.tail.set(format!("v{step}"));
        rt.frame(dt);
    }
    assert_eq!(
        rt.core().paint.fast.upload_prefix.cert_scans.get(),
        0,
        "headless Runtime::frame() without upload_prefix_proof() must perform zero certification walks"
    );

    let prev = rt.core().paint.keep.instances.clone();
    let p1 = rt.upload_prefix_proof().expect("first lazy proof");
    assert_eq!(rt.core().paint.fast.upload_prefix.cert_scans.get(), 1);
    assert!(p1.prefix_len >= 2 * BLOCK, "got {}", p1.prefix_len);
    assert!(same(&rt.instances[..p1.prefix_len], &prev[..p1.prefix_len]));

    // Repeated query on the same build (e.g. `next_instances_with_prefix` + `damage_skip_prefix`)
    // must hit the cached proof without re-walking the tree.
    let p2 = rt.upload_prefix_proof().expect("cached proof");
    assert_eq!(p1, p2);
    assert_eq!(rt.core().paint.fast.upload_prefix.cert_scans.get(), 1);
}

#[test]
fn small_and_non_kept_frames_bypass_prefix_certification_scan() {
    struct SmallScene {
        rows: usize,
        tail: LiveText,
    }
    fn view(s: &SmallScene, _: &mut Cx<SmallScene>) -> El {
        flat_rows(s.rows, &s.tail, true)
    }

    let dt = 1.0 / 60.0;
    // 1. Small panel (< MIN_UPLOAD_PREFIX_INSTANCES = 64 instances): zero scans even when queried.
    let mut small = Runtime::new(
        SmallScene {
            rows: 10,
            tail: LiveText::new("s0"),
        },
        view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    small.set_paint_keep_strict(true);
    small.set_paint_keep_copies(true);
    small.frame(0.0);
    assert!(small.instances.len() < super::super::MIN_UPLOAD_PREFIX_INSTANCES);
    let p0 = small.upload_prefix_proof().expect("small seed proof");
    assert_eq!((p0.prefix_len, p0.suffix_len), (0, 0));
    assert_eq!(small.core().paint.fast.upload_prefix.cert_scans.get(), 0);

    small.state.tail.set("s1");
    small.frame(dt);
    let p1 = small.upload_prefix_proof().expect("small steady proof");
    assert_ne!(p1.next_stream_gen, 0);
    assert_ne!(p1.next_stream_gen, p0.next_stream_gen);
    assert_eq!((p1.prefix_len, p1.suffix_len), (0, 0));
    assert_eq!(
        small.core().paint.fast.upload_prefix.cert_scans.get(),
        0,
        "frames below MIN_UPLOAD_PREFIX_INSTANCES must not run tree certification"
    );

    // 2. Large scene with `unshifted_kept == 0` (e.g. zoom/scale change): zero scans when queried.
    let mut large = Runtime::new(
        SmallScene {
            rows: 64,
            tail: LiveText::new("l0"),
        },
        view,
        (320.0, 480.0),
        Env::new(true, 1.0),
    );
    large.set_paint_keep_strict(true);
    large.set_paint_keep_copies(true);
    large.frame(0.0);
    let seed_gen = large
        .upload_prefix_proof()
        .expect("large seed")
        .next_stream_gen;
    assert_ne!(seed_gen, 0);
    large.set_viewport((320.0, 480.0), 2.0);
    large.frame(dt);
    assert_eq!(large.core().paint.keep.unshifted_kept, 0);
    let p_zoom = large.upload_prefix_proof().expect("scale change proof");
    assert_eq!((p_zoom.prefix_len, p_zoom.suffix_len), (0, 0));
    assert_eq!(
        large.core().paint.fast.upload_prefix.cert_scans.get(),
        0,
        "non-kept rebuilds must short-circuit before walking the tree"
    );
}

#[test]
fn wide_sibling_tree_memoizes_parent_inh_check_to_tree_depth() {
    struct WideScene {
        tail: LiveText,
    }
    fn view(s: &WideScene, _: &mut Cx<WideScene>) -> El {
        // 256 clean siblings + 1 dirty tail inside the same open parent container `list`.
        flat_rows(256, &s.tail, true)
    }

    let dt = 1.0 / 60.0;
    for copies_mode in [false, true] {
        let mut rt = Runtime::new(
            WideScene {
                tail: LiveText::new("w0"),
            },
            view,
            (320.0, 1600.0),
            Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.set_paint_keep_copies(copies_mode);
        rt.frame(0.0);
        rt.state.tail.set("w1");
        rt.frame(dt);

        let prev = rt.core().paint.keep.instances.clone();
        let before_inh = rt.core().paint.fast.upload_prefix.inh_eq_calls.get();
        let proof = rt.upload_prefix_proof().expect("wide sibling proof");
        let inh_calls = rt.core().paint.fast.upload_prefix.inh_eq_calls.get() - before_inh;

        assert!(proof.prefix_len >= 8 * BLOCK, "got {}", proof.prefix_len);
        assert!(same(&rt.instances[..proof.prefix_len], &prev[..proof.prefix_len]));
        assert!(
            inh_calls <= 4,
            "copies_mode={copies_mode}: expected O(depth) exported_inh_exact_eq calls, got {inh_calls}"
        );
    }
}