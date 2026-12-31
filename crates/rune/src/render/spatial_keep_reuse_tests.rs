//! Parity and reuse tests for `PaintKeep` across shifted `SpatialTree::cull_local_rect` windows
//! (wholly-inside visible subtrees) and renumbered `SpatialKind::Scroll` scopes (#13192).

#![forbid(unsafe_code)]

use rune_motion::NodeId;
use rune_paint::{Instance, NO_CLIP};
use rune_runtime::runtime::paint::spatial::{
    SpatialEntry, SpatialKind, SpatialTree, with_spatial_nodes_enabled,
};

use super::cpu_boot::{self, Scene, Target};
use crate::runtime::paint::PaintSlotExt as _;
use crate::{Color, Cx, El, Env, FontSmoothing, Runtime, ScrollSpec, col, el, row, text};

const CLEAR: [f32; 4] = [0.05, 0.06, 0.08, 1.0];

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn palette(i: usize) -> Color {
    let k = (i % 7) as f32;
    rgb(0.16 + 0.10 * k, 0.82 - 0.09 * k, 0.24 + 0.08 * ((i % 5) as f32))
}

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let core = rt.core();
    let mut scene = Scene::new(&core.instances, &core.text.atlas, &core.images, (w, h), CLEAR)
        .srgb_blend(core.srgb_blend())
        .fade_stops(core.fade_stops());
    let sn = core.spatial_nodes();
    if !sn.is_empty() {
        scene = scene.spatial_nodes(sn);
    }
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

fn max_channel_diff(a: &[u8], b: &[u8]) -> u8 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0)
}

fn key_idx<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core()
        .tree
        .find_slot(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
}

fn assert_instances_byte_eq<S: 'static>(a: &Runtime<S>, b: &Runtime<S>, label: &str) {
    let ba = bytemuck::cast_slice::<Instance, u8>(&a.core().instances);
    let bb = bytemuck::cast_slice::<Instance, u8>(&b.core().instances);
    assert_eq!(ba.len(), bb.len(), "{label}: instance byte count differs");
    assert_eq!(ba, bb, "{label}: instances are not byte-identical");
    assert_eq!(a.core().paint.seen, b.core().paint.seen, "{label}: seen differs");
    assert_eq!(a.core().hit.hits, b.core().hit.hits, "{label}: hits differ");
}

#[test]
fn whole_visible_subtrees_reuse_across_cull_window_shift() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col().key("list").w_full().gap(8.0);
        for i in 0..24 {
            let card = match i % 3 {
                // Full-width card (touches the unmoved X edges of `cull_local_rect`).
                0 => col()
                    .key(format!("card-{i}"))
                    .w_full()
                    .h(40.0)
                    .shrink_by(0.0)
                    .fill(rgb(0.12, 0.14, 0.18))
                    .child(el().size(180.0, 18.0).shrink_by(0.0).fill(palette(i))),
                // Inset rounded-clip card.
                1 => col()
                    .key(format!("card-{i}"))
                    .w(320.0)
                    .h(40.0)
                    .shrink_by(0.0)
                    .radius(6.0)
                    .clip_rounded(6.0)
                    .fill(rgb(0.14, 0.16, 0.22))
                    .child(el().size(200.0, 20.0).shrink_by(0.0).fill(palette(i + 1))),
                // Full-width rounded card with border.
                _ => col()
                    .key(format!("card-{i}"))
                    .w_full()
                    .h(40.0)
                    .shrink_by(0.0)
                    .padding(1.0)
                    .border(1.0, rgb(0.32, 0.36, 0.44))
                    .radius(4.0)
                    .fill(rgb(0.10, 0.12, 0.15))
                    .child(el().size(140.0, 16.0).shrink_by(0.0).fill(palette(i + 2))),
            };
            list = list.child(card);
        }
        col()
            .size(400.0, 200.0)
            .child(col().key("vp").size(400.0, 200.0).scroll(ScrollSpec::default()).child(list))
    }

    let mk = |en: bool| {
        with_spatial_nodes_enabled(en, || {
            let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            rt
        })
    };
    let mut strict = mk(true);
    let mut copy = mk(true);
    let mut fresh = mk(true);
    let mut ref_off = mk(false);
    strict.set_paint_keep_strict(true);
    copy.set_paint_keep_copies(true);

    let mut t = 2.0 / 60.0;
    let mut saw_whole_reuse = false;
    let mut saw_full_width_reuse = false;
    for y in [140.0_f32, 280.0, 420.0, 280.0, 140.0, 0.0] {
        let prev_builds = copy.core().paint.spatial.full_builds;
        let prev_cull = copy.core().paint.spatial.entries[1].cull_local_rect;
        with_spatial_nodes_enabled(true, || {
            for rt in [&mut strict, &mut copy, &mut fresh] {
                rt.update_if(|_, tx| {
                    tx.scroll_to_instant("vp", 0.0, y);
                    false
                });
            }
            strict.frame(t);
            copy.frame(t);
            fresh.core_mut().paint.keep.or_insert().off_once = true;
            fresh.frame(t);
        });
        with_spatial_nodes_enabled(false, || {
            ref_off.update_if(|_, tx| {
                tx.scroll_to_instant("vp", 0.0, y);
                false
            });
            ref_off.frame(t);
        });

        let label = format!("y={y}");
        assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: PaintKeep mismatch");
        assert_eq!(copy.spatial_nodes().len(), 2, "{label}: sid=1 must not spill");
        assert_instances_byte_eq(&copy, &fresh, &label);
        let px_copy = render_cpu(&copy, 400, 200);
        assert_eq!(max_channel_diff(&px_copy, &render_cpu(&fresh, 400, 200)), 0, "{label}: copy vs fresh");
        assert_eq!(max_channel_diff(&px_copy, &render_cpu(&ref_off, 400, 200)), 0, "{label}: copy vs non-spatial");

        let cur_cull = copy.core().paint.spatial.entries[1].cull_local_rect;
        if copy.core().paint.spatial.full_builds > prev_builds && cur_cull != prev_cull {
            let k = copy.core().paint.keep.or_init();
            let lo = prev_cull[1].max(cur_cull[1]) + 3.0;
            let hi = prev_cull[3].min(cur_cull[3]) - 3.0;
            for i in 0..24 {
                let idx = key_idx(&copy, &format!("card-{i}"));
                let b = k.shift[idx].bounds;
                let whole_y = b[1] >= lo && b[3] <= hi;
                let straddles_prev = (b[1] < prev_cull[1] + 3.0 && b[3] >= prev_cull[1] - 3.0)
                    || (b[3] > prev_cull[3] - 3.0 && b[1] <= prev_cull[3] + 3.0);
                let straddles_cur = (b[1] < cur_cull[1] + 3.0 && b[3] >= cur_cull[1] - 3.0)
                    || (b[3] > cur_cull[3] - 3.0 && b[1] <= cur_cull[3] + 3.0);
                if whole_y && copy.core().paint.seen[idx] && k.recs[idx].kept_copy() {
                    saw_whole_reuse = true;
                    if i % 3 == 0 {
                        saw_full_width_reuse = true;
                    }
                }
                if straddles_prev || straddles_cur {
                    assert!(
                        !k.recs[idx].kept_copy(),
                        "{label}: card-{i} straddling moved cull edge (b={b:?}, prev={prev_cull:?}, cur={cur_cull:?}) must repaint",
                    );
                }
            }
        }
        t += 1.0 / 60.0;
    }
    assert!(saw_whole_reuse, "expected visible subtree reuse across cull_local_rect shift");
    assert!(saw_full_width_reuse, "expected full-width visible card reuse when only Y cull edges move");
}

#[test]
fn unchanged_later_shelves_reuse_when_earlier_scope_opens_and_closes() {
    #[derive(Clone, Copy)]
    struct State {
        show_first: bool,
    }

    fn shelf(name: &'static str, track: &'static str, seed: usize) -> El {
        let cards = (0..8).map(move |k| {
            let mut c = col()
                .key(format!("{name}-card-{k}"))
                .size(70.0, 72.0)
                .shrink_by(0.0)
                .fill(palette(seed + k))
                .child(el().size(40.0, 20.0).shrink_by(0.0).fill(palette(seed + k + 3)));
            if k % 2 == 1 {
                c = c.radius(6.0).clip_rounded(6.0);
            }
            c
        });
        row()
            .key(name)
            .w_full()
            .h(80.0)
            .shrink_by(0.0)
            .scroll_x()
            .child(row().key(track).gap(6.0).children(cards))
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let first = if s.show_first {
            shelf("shelf-0", "shelf-0-track", 0)
        } else {
            el().key("shelf-0-slot").w_full().h(80.0).shrink_by(0.0)
        };
        col()
            .size(400.0, 280.0)
            .gap(8.0)
            .child(first)
            .child(shelf("shelf-1", "shelf-1-track", 2))
            .child(shelf("shelf-2", "shelf-2-track", 5))
    }

    let mk = |en: bool| {
        with_spatial_nodes_enabled(en, || {
            let mut rt = Runtime::new(State { show_first: false }, view, (400.0, 280.0), Env::new(true, 1.0));
            rt.frame(0.0);
            // Give shelf-1 a non-zero horizontal scroll offset so a stale spatial_id would shift pixels.
            rt.update_if(|_, tx| {
                tx.scroll_to_instant("shelf-1", 30.0, 0.0);
                false
            });
            rt.frame(1.0 / 60.0);
            rt.frame(2.0 / 60.0);
            rt
        })
    };
    let mut strict = mk(true);
    let mut copy = mk(true);
    let mut fresh = mk(true);
    let mut ref_off = mk(false);
    strict.set_paint_keep_strict(true);
    copy.set_paint_keep_copies(true);

    let mut t = 3.0 / 60.0;
    for show_first in [true, false, true] {
        let prev_s1_sid = copy.core().paint.spatial.cur_sid_of(key_idx(&copy, "shelf-1-track"));
        let prev_s2_sid = copy.core().paint.spatial.cur_sid_of(key_idx(&copy, "shelf-2-track"));
        assert_ne!(prev_s1_sid, 0);
        assert_ne!(prev_s2_sid, 0);

        with_spatial_nodes_enabled(true, || {
            for rt in [&mut strict, &mut copy, &mut fresh] {
                rt.update(|s, tx| {
                    tx.instant();
                    s.show_first = show_first;
                });
            }
            strict.frame(t);
            copy.frame(t);
            fresh.core_mut().paint.keep.or_insert().off_once = true;
            fresh.frame(t);
        });
        with_spatial_nodes_enabled(false, || {
            ref_off.update(|s, tx| {
                tx.instant();
                s.show_first = show_first;
            });
            ref_off.frame(t);
        });

        let label = format!("show_first={show_first}");
        let s1_track = key_idx(&copy, "shelf-1-track");
        let s2_track = key_idx(&copy, "shelf-2-track");
        let cur_s1_sid = copy.core().paint.spatial.cur_sid_of(s1_track);
        let cur_s2_sid = copy.core().paint.spatial.cur_sid_of(s2_track);
        assert_ne!(cur_s1_sid, 0, "{label}: shelf-1 must remain spatial");
        assert_ne!(cur_s2_sid, 0, "{label}: shelf-2 must remain spatial");
        assert_ne!(cur_s1_sid, prev_s1_sid, "{label}: shelf-1 scope must renumber");
        assert_ne!(cur_s2_sid, prev_s2_sid, "{label}: shelf-2 scope must renumber");

        let k = copy.core().paint.keep.or_init();
        assert!(k.recs[s1_track].kept_copy(), "{label}: shelf-1-track should be reused across renumber");
        assert!(k.recs[s2_track].kept_copy(), "{label}: shelf-2-track should be reused across renumber");

        assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: PaintKeep mismatch");
        let max_sid = copy.spatial_nodes().len();
        assert!(copy.core().instances.iter().all(|q| usize::from(q.spatial_id()) < max_sid));
        assert_instances_byte_eq(&copy, &fresh, &label);
        assert_eq!(
            copy.core().paint.spatial.cur_sid_of(s1_track),
            fresh.core().paint.spatial.cur_sid_of(key_idx(&fresh, "shelf-1-track")),
            "{label}: shelf-1 cur_node_sid mismatch",
        );
        assert_eq!(
            copy.core().paint.spatial.cur_sid_of(s2_track),
            fresh.core().paint.spatial.cur_sid_of(key_idx(&fresh, "shelf-2-track")),
            "{label}: shelf-2 cur_node_sid mismatch",
        );
        let px_copy = render_cpu(&copy, 400, 280);
        assert_eq!(max_channel_diff(&px_copy, &render_cpu(&fresh, 400, 280)), 0, "{label}: copy vs fresh");
        assert_eq!(max_channel_diff(&px_copy, &render_cpu(&ref_off, 400, 280)), 0, "{label}: copy vs non-spatial");
        t += 1.0 / 60.0;
    }
}

#[test]
fn renumbered_scope_unit_guards_and_rest_cleanup() {
    let vp = [0.0, 0.0, 400.0, 200.0];
    let mk_scroll = |parent: u16, id: u64, idx: usize, outline_glide: bool| SpatialEntry {
        parent,
        node_id: NodeId(id),
        node_idx: idx,
        kind: SpatialKind::Scroll,
        scroll_axes: [false, true],
        outline_glide,
        local_clip_px: vp,
        ..SpatialEntry::IDENTITY
    };

    let mut sp = SpatialTree::default();
    sp.begin_pass(false, vp, 1, true);
    let old_parent = sp.push_entry(mk_scroll(0, 10, 1, false), 1.0).unwrap();
    let old_child = sp.push_entry(mk_scroll(old_parent, 20, 2, false), 1.0).unwrap();
    assert_eq!((old_parent, old_child), (1, 2));
    sp.record_node_sid(3, 6, old_child);
    sp.record_node_sid(4, 6, old_child);
    sp.record_node_sid(5, 6, 0);

    // Next pass inserts a new earlier scope (id=5), shifting 10 -> 2 and nested 20 -> 3.
    sp.begin_pass(false, vp, 2, true);
    let inserted = sp.push_entry(mk_scroll(0, 5, 1, false), 1.0).unwrap();
    let new_parent = sp.push_entry(mk_scroll(0, 10, 2, false), 1.0).unwrap();
    let new_child = sp.push_entry(mk_scroll(new_parent, 20, 3, false), 1.0).unwrap();
    assert_eq!((inserted, new_parent, new_child), (1, 2, 3));
    assert_eq!(sp.came_from_of(inserted), None);
    assert_eq!(sp.came_from_of(new_parent), Some(old_parent));
    assert_eq!(sp.came_from_of(new_child), Some(old_child));

    sp.active_stack.push((3, new_child));
    let prev_cull = [0.0, -100.0, 400.0, 300.0];
    let cur_cull = [0.0, 40.0, 400.0, 440.0];
    sp.prev_scopes[usize::from(old_child)].cull_local_rect = prev_cull;
    sp.entries[usize::from(new_child)].cull_local_rect = cur_cull;

    // Owner of top scope is rejected; child node is accepted with bounded shifted cull rects.
    assert_eq!(sp.renumbered_scope(3, 3), None);
    assert_eq!(sp.renumbered_scope(4, 3), Some((old_child, prev_cull, cur_cull)));

    // Unbounded, empty, or non-finite shifted cull rects fail closed.
    for bad in [NO_CLIP, [0.0; 4], [0.0, f32::NAN, 400.0, 440.0], [0.0, f32::NEG_INFINITY, 400.0, 440.0]] {
        sp.entries[usize::from(new_child)].cull_local_rect = bad;
        assert_eq!(sp.renumbered_scope(4, 3), None, "bad={bad:?}");
    }
    // Identical cull rect passes; non-Scroll kind fails closed.
    sp.entries[usize::from(new_child)].cull_local_rect = prev_cull;
    assert_eq!(sp.renumbered_scope(4, 3), Some((old_child, prev_cull, prev_cull)));
    sp.entries[usize::from(new_child)].kind = SpatialKind::Sticky;
    assert_eq!(sp.renumbered_scope(4, 3), None);
    sp.entries[usize::from(new_child)].kind = SpatialKind::Scroll;

    // Subtree scope check allows `old_child` and `0`, rejects a distinct nested scope.
    assert!(sp.prev_subtree_in_scope(3, 3, old_child));
    sp.prev_node_sid[5] = old_parent;
    assert!(!sp.prev_subtree_in_scope(3, 3, old_child));
    sp.prev_node_sid[5] = 0;

    // Renumbering copied node sids rewrites `old_child` -> `new_child` and keeps `0` untouched.
    sp.copy_kept_node_sids(4, 3, 3);
    sp.renumber_kept_sids(4, 3, old_child);
    assert_eq!(&sp.cur_node_sid[4..7], &[new_child, new_child, 0]);

    // `rest` frees transient `came_from` scratch; `release_hidden` returns to 0 heap bytes.
    sp.rest(true);
    assert_eq!(sp.came_from_of(new_child), None);
    sp.release_hidden();
    assert_eq!(sp.heap_bytes(), 0);
}

#[test]
fn blurred_sibling_during_scroll_jump_keeps_text_paint_consistent() {
    fn view(blur_count: &u8, _: &mut Cx<u8>) -> El {
        let left = col()
            .key("left")
            .size(200.0, 200.0)
            .scroll(ScrollSpec::default())
            .child(text("Heading").key("heading").mt(140.0).h(24.0))
            .child(text("Footer").key("footer").mt(170.0).h(24.0));
        let right = col()
            .key("right")
            .size(100.0, 200.0)
            .scroll(ScrollSpec::default())
            .children((*blur_count >= 1).then(|| text("Soft").blur(4.0)));
        let extra = col()
            .key("extra")
            .size(100.0, 200.0)
            .scroll(ScrollSpec::default())
            .children((*blur_count >= 2).then(|| text("Soft2").blur(4.0)));
        row().size(400.0, 200.0).child(left).child(right).child(extra)
    }

    for spatial in [true, false] {
        for scale in [1.0_f32, 1.25] {
            for blur_count in [1u8, 2] {
                with_spatial_nodes_enabled(spatial, || {
                    let mk = || {
                        let mut rt = Runtime::new(0u8, view, (400.0, 200.0), Env::new(true, scale));
                        rt.set_system_reduced_motion(false);
                        rt.set_spatial_nodes_enabled(spatial);
                        rt.set_font_smoothing(FontSmoothing::WindfoilChromium);
                        rt.frame(0.0);
                        rt
                    };
                    let mut strict = mk();
                    let mut copy = mk();
                    let mut fresh = mk();
                    strict.set_paint_keep_strict(true);
                    copy.set_paint_keep_copies(true);
                    assert!(strict.core().text.draws_outline_glides());

                    for rt in [&mut strict, &mut copy, &mut fresh] {
                        rt.update(|n, tx| {
                            *n = blur_count;
                            tx.scroll_into_view("footer");
                        });
                    }
                    strict.frame(1.0 / 60.0);
                    copy.frame(1.0 / 60.0);
                    fresh.core_mut().paint.keep.or_insert().off_once = true;
                    fresh.frame(1.0 / 60.0);

                    let label = format!("spatial={spatial} scale={scale} blurs={blur_count}");
                    if spatial {
                        assert!(
                            strict.core().paint.spatial.retry_count >= blur_count,
                            "{label}: expected >= {blur_count} spatial spill retries, got {}",
                            strict.core().paint.spatial.retry_count
                        );
                    }
                    assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: jump frame mismatch");
                    assert_instances_byte_eq(&copy, &fresh, &format!("{label} jump"));

                    for step in 1..=8 {
                        strict.frame(1.0 / 60.0);
                        copy.frame(1.0 / 60.0);
                        fresh.core_mut().paint.keep.or_insert().off_once = true;
                        fresh.frame(1.0 / 60.0);
                        assert_eq!(
                            strict.paint_keep_mismatches(),
                            0,
                            "{label} step={step}: mismatch"
                        );
                        assert_instances_byte_eq(&copy, &fresh, &format!("{label} step={step}"));
                    }
                });
            }
        }
    }
}
