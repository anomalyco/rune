//! Regression tests verifying virtual-culled rows park Stage-1 shapes in `CulledShapeCache`
//! during `retire_removed_nodes` and clear `ApplyScratch::culled` at the end of `finalize_apply`.

use super::eager_scroll_cull_tests::{DT, assert_instances_bit_identical};
use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, TextStyle, col, el, row, text};

const ROW_H: f32 = 34.0;
const VP_H: f32 = 340.0; // 10 rows per viewport

#[derive(Clone)]
struct VrState {
    count: usize,
    secure: bool,
    show_extra: bool,
    tick: u32,
}

fn vr_view(s: &VrState, _: &mut Cx<VrState>) -> El {
    let _ = s.tick;
    let style = TextStyle::new(13.0, 400.0);
    let list = col()
        .key("rows")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows_key_with(
            s.count,
            ROW_H,
            |_: &VrState, i, emit| emit(&format!("r{i}")),
            move |st: &VrState, i| {
                let mut label = text(format!("Message {i:04} — caf\u{00E9} harbor lantern"))
                    .key(format!("t{i}"))
                    .font(style)
                    .color(Color::WHITE)
                    .h(ROW_H);
                if st.secure {
                    label = label.secure();
                }
                row().key(format!("r{i}")).w_full().h(ROW_H).child(label)
            },
        )
        .virtual_overscan(0.0, 0.0);

    let vp = col()
        .key("vp")
        .w_full()
        .h(VP_H)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(list);

    let mut root = col()
        .key("root")
        .w_full()
        .h_full()
        .child(el().h(1.0))
        .child(el().h(1.0));
    if s.show_extra {
        root = root.child(
            text("Ephemeral sentinel — caf\u{00E9} unique 9230")
                .key("extra")
                .font(style)
                .color(Color::WHITE)
                .h(20.0),
        );
    }
    root.child(vp)
}

fn make_rt(state: VrState) -> Runtime<VrState> {
    let mut rt = Runtime::new(state, vr_view, (480.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn scroll_y(rt: &mut Runtime<VrState>, y: f32) {
    rt.update_if(|_, tx| {
        tx.scroll_to_y("vp", y);
        false
    });
    rt.frame(DT);
}

#[test]
fn four_pass_virtual_rows_roundtrip_zero_reshapes_and_bit_exact_paint() {
    let count = 200usize;
    let init = VrState {
        count,
        secure: false,
        show_extra: false,
        tick: 0,
    };
    let mut rt = make_rt(init.clone());
    let mut ref_rt = make_rt(init);

    let pages = (count * ROW_H as usize) / VP_H as usize;
    let offsets: Vec<f32> = (0..pages).map(|p| (p as f32) * VP_H).collect();

    #[cfg(feature = "text-full")]
    let mut shaped_after_pass1 = 0u32;

    for pass in 0..4usize {
        for i in 1..offsets.len() {
            let target_y = if pass % 2 == 0 {
                offsets[i]
            } else {
                offsets[offsets.len() - 1 - i]
            };
            scroll_y(&mut rt, target_y);
            scroll_y(&mut ref_rt, target_y);
            // Flush unheld stale + parked shapes on the reference runtime so returning rows reshape
            // from scratch while preserving live mounted layouts and scroll state.
            ref_rt.core_mut().text.rest_held_only();
            if i % 4 == 0 || i + 1 == offsets.len() {
                assert_instances_bit_identical(
                    rt.instances(),
                    ref_rt.instances(),
                    &format!("pass {pass} step {i} y={target_y}"),
                );
            }
        }
        #[cfg(feature = "text-full")]
        if pass == 0 {
            shaped_after_pass1 = rt.core().text.shaped;
            assert!(
                shaped_after_pass1 >= count as u32,
                "pass 0 must shape all {count} rows, got {shaped_after_pass1}",
            );
            assert!(
                rt.core().text.cached_layout_count() < count,
                "probationary scrolled-past rows must age out of layouts (cached={})",
                rt.core().text.cached_layout_count(),
            );
        } else {
            assert_eq!(
                rt.core().text.shaped,
                shaped_after_pass1,
                "pass {pass} must perform 0 reshapes (pass1={shaped_after_pass1}, now={})",
                rt.core().text.shaped,
            );
            assert!(
                ref_rt.core().text.shaped > shaped_after_pass1,
                "unparked reference must reshape returning rows on pass {pass}",
            );
        }
    }
}

#[test]
fn rest_clears_parked_virtual_row_shapes() {
    let mut rt = make_rt(VrState {
        count: 80,
        secure: false,
        show_extra: false,
        tick: 0,
    });
    for page in 1..=3 {
        scroll_y(&mut rt, (page as f32) * VP_H);
    }
    rt.rest();
    #[cfg(feature = "text-full")]
    let shaped_before = rt.core().text.shaped;
    scroll_y(&mut rt, 0.0);
    #[cfg(feature = "text-full")]
    assert!(
        rt.core().text.shaped > shaped_before,
        "returning rows must reshape after rest() (before={shaped_before}, after={})",
        rt.core().text.shaped,
    );
}

#[test]
fn redacted_virtual_rows_are_never_parked() {
    let mut rt = make_rt(VrState {
        count: 80,
        secure: true,
        show_extra: false,
        tick: 0,
    });
    for page in 1..=3 {
        scroll_y(&mut rt, (page as f32) * VP_H);
    }
    #[cfg(feature = "text-full")]
    let shaped_before = rt.core().text.shaped;
    scroll_y(&mut rt, 0.0);
    #[cfg(feature = "text-full")]
    assert!(
        rt.core().text.shaped >= shaped_before + 10,
        "redacted rows must reshape on return (before={shaped_before}, after={})",
        rt.core().text.shaped,
    );
}

#[test]
fn stale_text_epoch_virtual_rows_are_not_parked() {
    let mut rt = make_rt(VrState {
        count: 80,
        secure: false,
        show_extra: false,
        tick: 0,
    });
    let (epoch0, orig_sans, orig_mono) = {
        let t = &rt.core().text;
        let (sans, mono) = t.families();
        (t.text_epoch(), sans.to_owned(), mono.to_owned())
    };
    let next_sans = if orig_sans == "monospace" {
        "sans-serif"
    } else {
        "monospace"
    };
    #[cfg(feature = "text-full")]
    let shaped_after_init = rt.core().text.shaped;
    let vp_id = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("vp"))
        .unwrap()
        .id;
    assert!(rt.core_mut().text.set_families(next_sans, &orig_mono));
    let epoch1 = rt.core().text.text_epoch();
    assert_ne!(epoch1, epoch0);

    // Move the scroll offset and force a full rebuild in one commit so `frame()` does not first
    // relayout and re-stamp rows 0..10 in `epoch1` before `finish_scroll_requests` culls them.
    rt.core_mut().scroll.scrolls.entry(vp_id).or_default().offset = f64::from(VP_H);
    rt.update(|s, tx| {
        tx.instant();
        s.tick += 1;
    });
    rt.frame(DT);
    let culled_stale = !rt.core().commit.virtual_culled().is_empty();
    #[cfg(feature = "text-full")]
    let shaped_after_cull = rt.core().text.shaped;

    for page in 2..=3 {
        scroll_y(&mut rt, (page as f32) * VP_H);
    }
    #[cfg(feature = "text-full")]
    let shaped_before = rt.core().text.shaped;
    scroll_y(&mut rt, 0.0);
    #[cfg(feature = "text-full")]
    let shaped_after = rt.core().text.shaped;
    let mut seen_fresh = 0usize;
    let mut all_fresh = true;
    for n in &rt.core().tree.nodes {
        if n.path.as_str().starts_with("root/vp/rows/") && n.text_layout().is_some() {
            seen_fresh += 1;
            all_fresh &= n.text_epoch() == epoch1;
        }
    }
    rt.core_mut().text.set_families(&orig_sans, &orig_mono);

    assert!(culled_stale, "rows 0..10 must be virtual-culled during the epoch-bump rebuild");
    #[cfg(feature = "text-full")]
    assert_eq!(
        shaped_after_cull,
        shaped_after_init + 10,
        "only newly mounted rows 10..20 may shape when culling stale rows 0..10",
    );
    #[cfg(feature = "text-full")]
    assert!(
        shaped_after > shaped_before,
        "stale-epoch virtual rows must reshape (before={shaped_before}, after={shaped_after})",
    );
    assert!(
        seen_fresh > 0 && all_fresh,
        "remounted rows must carry the new text epoch (seen={seen_fresh})",
    );
}

#[test]
fn non_cull_removal_after_virtual_cull_does_not_park_from_stale_scratch() {
    let mut rt = make_rt(VrState {
        count: 80,
        secure: false,
        show_extra: false,
        tick: 0,
    });

    // Commit 2: virtual-cull rows 0..10 and mount `extra` as a single-hit node.
    rt.update(|s, tx| {
        tx.instant();
        tx.scroll_to_y("vp", VP_H);
        s.show_extra = true;
        s.tick += 1;
    });
    rt.frame(DT);
    assert!(!rt.core().commit.virtual_culled().is_empty());
    assert!(
        rt.core().commit.apply_scratch.culled.is_empty(),
        "finalize_apply must clear scratch.culled after a virtual-cull commit",
    );

    // Commit 3: remove `extra` on a non-cull commit (must not inherit stale `scratch.culled` bits).
    rt.update(|s, tx| {
        tx.instant();
        s.show_extra = false;
        s.tick += 1;
    });
    rt.frame(DT);
    assert!(rt.core().commit.virtual_culled().is_empty());
    assert!(rt.core().commit.apply_scratch.culled.is_empty());

    // Advance past `PROB_MAX_AGE_COMMITS` so `extra` evicts from `layouts`.
    for _ in 0..2 {
        rt.update(|s, tx| {
            tx.instant();
            s.tick += 1;
        });
        rt.frame(DT);
    }

    #[cfg(feature = "text-full")]
    let shaped_before = rt.core().text.shaped;
    rt.update(|s, tx| {
        tx.instant();
        s.show_extra = true;
        s.tick += 1;
    });
    rt.frame(DT);
    #[cfg(feature = "text-full")]
    assert!(
        rt.core().text.shaped > shaped_before,
        "non-cull removed node must not be parked (before={shaped_before}, after={})",
        rt.core().text.shaped,
    );
}