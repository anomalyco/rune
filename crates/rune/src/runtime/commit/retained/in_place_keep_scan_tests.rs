//! `PaintKeep` `fast_clean_own` regression tests for in-place `RetainedRegion` splices and
//! exclusion of cloned `input` spans on the full-buffer `eligibility.rs` splice path.

#![forbid(unsafe_code)]

use super::DT;
use crate::runtime::paint::PaintSlotExt as _;
use crate::{Color, Cx, El, Env, RetainedRegion, Runtime, TextEdit, TextStyle, col, el, text_input};

fn node_idx<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node with key {key:?}"))
}

fn assert_instances_bit_identical(
    a: &[crate::render::Instance],
    b: &[crate::render::Instance],
    label: &str,
) {
    assert_eq!(a.len(), b.len(), "{label}: instance count mismatch");
    for (idx, (ia, ib)) in a.iter().zip(b).enumerate() {
        assert_eq!(ia.rect.map(f32::to_bits), ib.rect.map(f32::to_bits), "{label}[{idx}].rect");
        assert_eq!(ia.radii.map(f32::to_bits), ib.radii.map(f32::to_bits), "{label}[{idx}].radii");
        assert_eq!(ia.fill.map(f32::to_bits), ib.fill.map(f32::to_bits), "{label}[{idx}].fill");
        assert_eq!(ia.border.map(f32::to_bits), ib.border.map(f32::to_bits), "{label}[{idx}].border");
        assert_eq!(ia.params.map(f32::to_bits), ib.params.map(f32::to_bits), "{label}[{idx}].params");
        if ia.kind() == Some(crate::render::Kind::Glyph) && ia.radii[3] == 0.0 {
            assert_eq!(
                [ia.uv[2], ia.uv[3]].map(f32::to_bits),
                [ib.uv[2], ib.uv[3]].map(f32::to_bits),
                "{label}[{idx}].uv[2..4]",
            );
        } else {
            assert_eq!(ia.uv.map(f32::to_bits), ib.uv.map(f32::to_bits), "{label}[{idx}].uv");
        }
        assert_eq!(ia.clip.map(f32::to_bits), ib.clip.map(f32::to_bits), "{label}[{idx}].clip");
        assert_eq!(ia.fade, ib.fade, "{label}[{idx}].fade");
    }
}

#[test]
fn in_place_retained_splice_enables_fast_clean_own_with_parity() {
    struct State {
        edit: TextEdit,
        ext_edit: TextEdit,
        region: RetainedRegion,
        has_suffix: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let host = s
            .region
            .view("composer-host", |s: &State, _| {
                col().key("composer-inner").w_full().child(
                    text_input(&s.edit, TextStyle::new(14.0, 400.0))
                        .key("composer")
                        .w_full()
                        .on_edit(|a: &mut State| &mut a.edit),
                )
            })
            .w_full()
            .padding(8.0);
        let mut root = col()
            .key("root")
            .size(600.0, 400.0)
            .child(el().key("pre-box").size(40.0, 12.0).fill(Color::WHITE))
            .child(
                text_input(&s.ext_edit, TextStyle::new(14.0, 400.0))
                    .key("ext-input")
                    .w_full()
                    .on_edit(|a: &mut State| &mut a.ext_edit),
            )
            .child(host);
        if s.has_suffix {
            root = root.child(el().key("post-box").size(40.0, 12.0).fill(Color::BLACK));
        }
        root
    }

    const MAX_CLEAN_FAST_ATTEMPTS: u64 = 16;

    for has_suffix in [true, false] {
        let make = |force_copy: bool| {
            let mut rt = Runtime::new(
                State {
                    edit: TextEdit::new("hi"),
                    ext_edit: TextEdit::new("search"),
                    region: RetainedRegion::new(),
                    has_suffix,
                },
                view,
                (600.0, 400.0),
                Env::new(true, 1.0),
            );
            rt.set_paint_keep_strict(true);
            if force_copy {
                rt.set_paint_keep_copies(true);
            }
            rt.frame(0.0);
            rt.click("composer");
            rt.frame(DT);
            rt
        };
        let (mut rt_verify, mut rt_copy, mut rt_full) = (make(false), make(true), make(false));
        let start = node_idx(&rt_verify, "composer-host") + 1;
        let total = rt_verify.core().tree.nodes.len();
        let post_box_idx = has_suffix.then(|| node_idx(&rt_verify, "post-box"));
        let end = post_box_idx.unwrap_or(total);
        let pre_box_idx = node_idx(&rt_verify, "pre-box");
        let ext_input_idx = node_idx(&rt_verify, "ext-input");
        let expected_spans: Vec<(u32, u32)> = if end < total {
            vec![(0, start as u32), (end as u32, total as u32)]
        } else {
            vec![(0, start as u32)]
        };
        let ext_epoch_verify = rt_verify.core().tree.nodes[ext_input_idx].epoch;
        let ext_epoch_copy = rt_copy.core().tree.nodes[ext_input_idx].epoch;

        // Step 1 warms `PaintKeep::end` / `fits_stamp`; step >= 2 asserts `last_clean_span_fast`
        // whenever the process-wide `EPOCH` did not advance concurrently between `note_same_id_topo`
        // and `keep_begin` (retrying only on concurrent `EPOCH` drift under parallel `cargo test`).
        let (mut verify_hit, mut copy_hit) = (false, false);
        for step in 1u64..=(1 + MAX_CLEAN_FAST_ATTEMPTS) {
            let ch = if step.is_multiple_of(2) { "b" } else { "a" };
            for rt in [&mut rt_verify, &mut rt_copy] {
                rt.update_retained(|s, tx| {
                    s.edit.insert(ch);
                    tx.instant();
                    assert!(s.region.invalidate());
                });
                rt.frame(DT);
            }
            rt_full.update(|s, tx| {
                s.edit.insert(ch);
                tx.instant();
            });
            rt_full.core_mut().paint.keep.or_insert().off_once = true;
            rt_full.frame(DT);

            for (mode, rt, ext_epoch, hit) in [
                ("verify", &rt_verify, ext_epoch_verify, &mut verify_hit),
                ("copy", &rt_copy, ext_epoch_copy, &mut copy_hit),
            ] {
                let label = format!("suffix={has_suffix} step={step} mode={mode}");
                assert_eq!(rt.core().commit.memo_reuse.in_place_retained_splices, step, "{label}");
                assert_eq!(rt.retained_stats().splices, step, "{label}: splices");
                assert_eq!(rt.retained_stats().fallbacks, 0, "{label}: fallbacks");
                assert_eq!(rt.core().tree.nodes[ext_input_idx].epoch, ext_epoch, "{label}: ext-input epoch");
                let k = rt.core().paint.keep.or_init();
                assert!(k.on && k.last_same_topo_fast, "{label}: same_topo_fast");
                assert_eq!(k.same_topo_clean_spans(), expected_spans.as_slice(), "{label}: clean_spans");
                if step >= 2 {
                    if k.same_topo_epoch_matched_last_paint() {
                        assert!(k.last_clean_span_fast, "{label}: clean_span_fast");
                    }
                    *hit |= k.last_clean_span_fast;
                }
                assert!(k.recs[pre_box_idx].keep(), "{label}: pre-box kept");
                assert!(!k.recs[ext_input_idx].keep(), "{label}: ext-input remains unkept");
                if let Some(idx) = post_box_idx {
                    assert!(k.recs[idx].keep(), "{label}: post-box kept");
                }
                assert_eq!(rt.paint_keep_mismatches(), 0, "{label}: mismatches");
                assert_instances_bit_identical(rt.instances(), rt_full.instances(), &label);
            }
            if verify_hit && copy_hit {
                break;
            }
        }
        assert!(
            verify_hit,
            "suffix={has_suffix}: verify never hit last_clean_span_fast across {MAX_CLEAN_FAST_ATTEMPTS} attempts (concurrent EPOCH drift)",
        );
        assert!(
            copy_hit,
            "suffix={has_suffix}: copy never hit last_clean_span_fast across {MAX_CLEAN_FAST_ATTEMPTS} attempts (concurrent EPOCH drift)",
        );
    }
}

#[test]
fn full_buffer_retained_splice_cloned_input_span_stays_excluded_from_clean_spans() {
    struct State {
        a: RetainedRegion,
        b: RetainedRegion,
        white: bool,
        ext_edit: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let host_a = s
            .a
            .view("host-a", |s: &State, _| {
                el().key("lamp-a")
                    .size(24.0, 24.0)
                    .fill(if s.white { Color::WHITE } else { Color::BLACK })
            })
            .size(24.0, 24.0);
        let host_b = s
            .b
            .view("host-b", |s: &State, _| {
                el().key("lamp-b")
                    .size(24.0, 24.0)
                    .fill(if s.white { Color::WHITE } else { Color::BLACK })
            })
            .size(24.0, 24.0);
        col()
            .key("root")
            .size(320.0, 240.0)
            .child(
                col()
                    .key("ext-box")
                    .size(200.0, 40.0)
                    .child(el().key("ext-bg").size(16.0, 12.0).fill(Color::WHITE))
                    .child(
                        text_input(&s.ext_edit, TextStyle::new(14.0, 400.0))
                            .key("ext-input")
                            .size(160.0, 24.0)
                            .on_edit(|a: &mut State| &mut a.ext_edit),
                    ),
            )
            .child(host_a)
            .child(host_b)
            .child(el().key("tail").size(16.0, 16.0).fill(Color::WHITE))
    }

    let make = |force_copy: bool| {
        let mut rt = Runtime::new(
            State {
                a: RetainedRegion::new(),
                b: RetainedRegion::new(),
                white: false,
                ext_edit: TextEdit::new("keep"),
            },
            view,
            (320.0, 240.0),
            Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        if force_copy {
            rt.set_paint_keep_copies(true);
        }
        rt.frame(0.0);
        rt
    };
    let (mut rt_verify, mut rt_copy, mut rt_full) = (make(false), make(true), make(false));
    let ext_box_idx = node_idx(&rt_verify, "ext-box");
    let ext_bg_idx = node_idx(&rt_verify, "ext-bg");
    let ext_input_idx = node_idx(&rt_verify, "ext-input");

    let mut white = false;
    for step in 1u64..=2 {
        white = !white;
        for rt in [&mut rt_verify, &mut rt_copy] {
            rt.update_retained(|s, tx| {
                s.white = white;
                tx.instant();
                assert!(s.a.invalidate());
                assert!(s.b.invalidate());
            });
            rt.frame(DT);
        }
        rt_full.update(|s, tx| {
            s.white = white;
            tx.instant();
        });
        rt_full.core_mut().paint.keep.or_insert().off_once = true;
        rt_full.frame(DT);

        for (mode, rt) in [("verify", &rt_verify), ("copy", &rt_copy)] {
            let label = format!("step={step} mode={mode}");
            assert_eq!(rt.core().commit.memo_reuse.in_place_retained_splices, 0, "{label}");
            assert_eq!(rt.retained_stats().splices, step, "{label}: splices");
            assert_eq!(rt.retained_stats().fallbacks, 0, "{label}: fallbacks");
            let k = rt.core().paint.keep.or_init();
            assert!(k.on && k.last_same_topo_fast, "{label}: same_topo_fast");
            let spans = k.same_topo_clean_spans();
            for (name, idx) in [("ext-box", ext_box_idx), ("ext-bg", ext_bg_idx), ("ext-input", ext_input_idx)] {
                assert!(
                    !spans.iter().any(|&(s, e)| (s as usize..e as usize).contains(&idx)),
                    "{label}: cloned-input span containing {name} ({idx}) must stay excluded from {spans:?}",
                );
            }
            assert_eq!(rt.paint_keep_mismatches(), 0, "{label}: mismatches");
            assert_instances_bit_identical(rt.instances(), rt_full.instances(), &label);
        }
    }
}
