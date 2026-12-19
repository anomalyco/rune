//! Tests for subtree-scoped `El::cache` paint hashing (`#4383`):
//! unrelated hover, focus, scroll, selection, marks, caret blink, and `input_scroll` changes
//! preserve `RasterPass::Elide`, while every change affecting a cached subtree invalidates it
//! with exact CPU-rendered pixel parity against an uncached reference runtime.

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::render::cpu_boot::{CpuPainter, Scene as CpuScene, Target};
use crate::runtime::selectable::phase::{Event as SelEvent, Selection};
use crate::{
    Anim, Live, ScrollSpec, SelectionStyle, SystemMaterial, TextEdit,
    TextMark, TextStyle, Tx, col, el, row, text, text_input,
};

const BG: Color = Color { r: 0.08, g: 0.1, b: 0.14, a: 1.0 };
const PANEL: Color = Color { r: 0.18, g: 0.22, b: 0.28, a: 1.0 };
const ACCENT: Color = Color { r: 0.25, g: 0.62, b: 0.95, a: 1.0 };
const RED: Color = Color { r: 0.92, g: 0.26, b: 0.22, a: 1.0 };
const GREEN: Color = Color { r: 0.2, g: 0.82, b: 0.45, a: 1.0 };
const GOLD: Color = Color { r: 0.96, g: 0.78, b: 0.18, a: 1.0 };
const WHITE: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };

/// Written into `NodeCache::glyphs` when arming a resident cache entry. `close_cached_layer`
/// preserves `entry.glyphs` on `RasterPass::Elide` and replaces it with the freshly counted
/// glyphs on `RasterPass::Paint`, distinguishing real elision from paint-then-truncate.
const ELIDE_SENTINEL: usize = 987_654;

fn node_id<S: 'static>(rt: &Runtime<S>, key: &str) -> NodeId {
    rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node keyed {key:?}"))
        .id
}

fn node_path<S: 'static>(rt: &Runtime<S>, key: &str) -> String {
    rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node keyed {key:?}"))
        .path
        .to_string()
}

fn node_idx<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node keyed {key:?}"))
}

fn paint_hash_of<S: 'static>(rt: &Runtime<S>, id: NodeId) -> u64 {
    match rt.paint.node_caches.or_init().get(&id).expect("cached node entry").phase {
        RasterPhase::Raster { paint_hash } => paint_hash,
        RasterPhase::Live => panic!("expected RasterPhase::Raster, found Live"),
    }
}

/// Runs a frame and verifies `RuntimeCore::build` actually executed (never vacuously skipped).
fn frame_painted<S: 'static>(rt: &mut Runtime<S>, dt: f64, label: &str) {
    let before = rt.core().paint_count();
    if let Some(fast) = rt.paint.fast.get_mut() { fast.idle_stamp = None; }
    rt.frame(dt);
    assert!(rt.core().paint_count() > before, "{label}: expected paint pass to run");
}

/// Marks `id`'s current signature resident in the atlas and arms `ELIDE_SENTINEL` so the next
/// `build()` reveals directly whether `NodeCache::open` picked `RasterPass::Elide` or `Paint`.
fn arm_elide<S: 'static>(rt: &mut Runtime<S>, id: NodeId) -> u64 {
    let entry = rt.paint.node_caches.or_insert().get_mut(&id).expect("cached node entry");
    let sig = entry.signature;
    let hash = match entry.phase {
        RasterPhase::Raster { paint_hash } => paint_hash,
        RasterPhase::Live => panic!("cannot arm elide on RasterPhase::Live entry"),
    };
    entry.glyphs = ELIDE_SENTINEL;
    rt.text.atlas.resident_caches.insert(id.0, sig);
    hash
}

fn assert_elided<S: 'static>(rt: &Runtime<S>, id: NodeId, expected_hash: u64, label: &str) {
    let entry = rt.paint.node_caches.or_init().get(&id).expect("cached node entry");
    assert_eq!(
        entry.glyphs, ELIDE_SENTINEL,
        "{label}: expected RasterPass::Elide (sentinel preserved), got RasterPass::Paint (glyphs={})",
        entry.glyphs
    );
    assert_eq!(paint_hash_of(rt, id), expected_hash, "{label}: paint_hash changed unexpectedly");
}

fn assert_repainted<S: 'static>(rt: &Runtime<S>, id: NodeId, label: &str) {
    let entry = rt.paint.node_caches.or_init().get(&id).expect("cached node entry");
    let repainted = matches!(entry.phase, RasterPhase::Live) || entry.glyphs != ELIDE_SENTINEL;
    assert!(repainted, "{label}: expected cached subtree to invalidate (Paint or Live), but it stayed Elide");
}

/// Renders via `CpuPainter` (whose `LayerCache` rasterizes `El::cache()` layers directly in
/// premultiplied sRGB `Bgra8Unorm` rather than `cpu_boot::paint`'s transient `f16` layer path).
fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let scene = CpuScene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), [0.0, 0.0, 0.0, 1.0])
        .srgb_blend(true).spatial_nodes(rt.spatial_nodes());
    CpuPainter::new(1).paint(&scene, &mut Target::new(&mut px, w, h)).expect("cpu_boot paints");
    px
}

/// Compares cached vs. uncached CPU-rendered BGRA8 frames concisely (avoiding full-buffer panic
/// dumps). Allows ±1 LSB per channel for offscreen translucent `Bgra8Unorm` blending.
fn assert_pixels_eq(got: &[u8], want: &[u8], w: u32, label: &str) {
    assert_eq!(got.len(), want.len(), "{label}: buffer length mismatch");
    let (mut diffs, mut max_diff, mut first) = (0usize, 0u8, None);
    for (i, (g, r)) in got.chunks_exact(4).zip(want.chunks_exact(4)).enumerate() {
        let d = g.iter().zip(r).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        if d > 1 {
            diffs += 1;
            max_diff = max_diff.max(d);
            first.get_or_insert((i as u32 % w, i as u32 / w, [g[0], g[1], g[2], g[3]], [r[0], r[1], r[2], r[3]]));
        }
    }
    if let Some((x, y, g, r)) = first {
        panic!("{label}: {diffs} px differ by >1 (max_diff={max_diff}), first at ({x},{y}) got={g:?} want={r:?}");
    }
}

fn set_selection<S: 'static>(rt: &mut Runtime<S>, key: &str, content: &str, range: (usize, usize)) {
    let path = node_path(rt, key);
    rt.core_mut().select_step(SelEvent::Select(Selection::new(path, content.to_owned(), range, range)));
}

#[test]
fn unrelated_sibling_hover_focus_scroll_selection_and_caret_blink_preserve_elide() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    struct S {
        edit: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let card = col()
            .key("card")
            .absolute(0.0, 0.0)
            .size(120.0, 80.0)
            .cache()
            .fill(PANEL)
            .child(el().size(40.0, 20.0).fill(ACCENT))
            .child(text("cached").font(TextStyle::new(14.0, 400.0)).color(WHITE));
        let outside_hover = el()
            .key("outside-hover")
            .absolute(150.0, 0.0)
            .size(80.0, 30.0)
            .fill(PANEL)
            .hover_fill(RED)
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(|_: &mut S, tx: &mut Tx| tx.live_only())
            .on_hover_change_any(|_, tx| tx.live_only());
        let outside_btn_a = el().key("outside-btn-a").absolute(150.0, 40.0).size(80.0, 24.0).focusable(true).fill(PANEL);
        let outside_btn_b = el().key("outside-btn-b").absolute(240.0, 40.0).size(80.0, 24.0).focusable(true).fill(PANEL);
        let outside_scroll = col()
            .key("outside-scroll")
            .absolute(150.0, 80.0)
            .size(100.0, 60.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().size(100.0, 240.0).fill(ACCENT));
        let outside_scroll_x = row()
            .key("outside-scroll-x")
            .absolute(260.0, 80.0)
            .size(100.0, 60.0)
            .scroll_x()
            .child(el().size(300.0, 60.0).fill(GREEN));
        let outside_text = text("hello outside text")
            .key("outside-text")
            .absolute(150.0, 160.0)
            .size(200.0, 24.0)
            .font(TextStyle::new(14.0, 400.0))
            .color(WHITE)
            .selectable(true)
            .selection_style(SelectionStyle::chromium());
        let outside_caret = text("caret outside")
            .key("outside-caret")
            .absolute(150.0, 200.0)
            .size(200.0, 24.0)
            .font(TextStyle::new(14.0, 400.0))
            .color(WHITE)
            .selectable(true)
            .caret_browsing(true);
        let outside_input = text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .single_line()
            .key("outside-input")
            .absolute(150.0, 240.0)
            .size(120.0, 24.0);
        el().size(400.0, 300.0)
            .fill(BG)
            .child(card)
            .child(outside_hover)
            .child(outside_btn_a)
            .child(outside_btn_b)
            .child(outside_scroll)
            .child(outside_scroll_x)
            .child(outside_text)
            .child(outside_caret)
            .child(outside_input)
    }

    let mut rt = Runtime::new(S { edit: TextEdit::default() }, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    rt.set_wheel_glide(false);
    rt.set_full_keyboard_access(true);
    rt.set_system_caret_blink(Some((0.5, 0.5)));
    rt.window_focus(true);
    rt.set_live_visible(true);
    rt.frame(0.0);

    let card_id = node_id(&rt, "card");
    let scroll_y_id = node_id(&rt, "outside-scroll");
    let scroll_x_id = node_id(&rt, "outside-scroll-x");
    let outside_btn_a_path = node_path(&rt, "outside-btn-a");
    let outside_btn_b_path = node_path(&rt, "outside-btn-b");
    let outside_text_path = node_path(&rt, "outside-text");
    let outside_caret_path = node_path(&rt, "outside-caret");
    let outside_input_path = node_path(&rt, "outside-input");
    let base_hash = arm_elide(&mut rt, card_id);
    let commits0 = rt.stats.commits;

    // 1. Hovering an unrelated sibling updates `hovered` and `hover_within` yet preserves Elide.
    rt.pointer_move(190.0, 15.0);
    frame_painted(&mut rt, 1.0 / 60.0, "hover outside enter");
    assert!(rt.pointer.hovered.is_some());
    assert!(!rt.pointer.hover_within.is_empty());
    assert_eq!(rt.stats.commits, commits0);
    assert_elided(&rt, card_id, base_hash, "hover outside enter");

    rt.pointer_move(395.0, 295.0);
    frame_painted(&mut rt, 1.0 / 60.0, "hover outside leave");
    assert_eq!(rt.stats.commits, commits0);
    assert_elided(&rt, card_id, base_hash, "hover outside leave");

    // 2. Moving keyboard focus among unrelated siblings preserves Elide (use `set_focus` to
    // avoid `Action::Key` Tab's own local commit so `same_commit` elision is exercised).
    rt.set_focus(Some(outside_btn_a_path), true);
    frame_painted(&mut rt, 1.0 / 60.0, "focus outside-btn-a");
    assert_eq!(rt.focused_key().as_deref(), Some("outside-btn-a"));
    assert_eq!(rt.stats.commits, commits0);
    assert_elided(&rt, card_id, base_hash, "focus outside-btn-a");

    rt.set_focus(Some(outside_btn_b_path), true);
    frame_painted(&mut rt, 1.0 / 60.0, "focus outside-btn-b");
    assert_eq!(rt.focused_key().as_deref(), Some("outside-btn-b"));
    assert_eq!(rt.stats.commits, commits0);
    assert_elided(&rt, card_id, base_hash, "focus outside-btn-b");

    // 3. Scrolling unrelated vertical and horizontal containers preserves Elide.
    rt.wheel(200.0, 110.0, -40.0);
    frame_painted(&mut rt, 1.0 / 60.0, "scroll unrelated vertical");
    assert!(rt.scroll.scrolls.get(&scroll_y_id).is_some_and(|st| st.offset > 0.0));
    assert_eq!(rt.stats.commits, commits0);
    assert_elided(&rt, card_id, base_hash, "scroll unrelated vertical");

    rt.wheel_ended();
    rt.wheel_xy(310.0, 110.0, -40.0, 0.0);
    frame_painted(&mut rt, 1.0 / 60.0, "scroll unrelated horizontal");
    assert!(rt.scroll.scrolls.get(&scroll_x_id).is_some_and(|st| st.x.offset > 0.0));
    assert_eq!(rt.stats.commits, commits0);
    assert_elided(&rt, card_id, base_hash, "scroll unrelated horizontal");

    // 4. Selecting text outside + toggling window focus preserves Elide.
    set_selection(&mut rt, "outside-text", "hello outside text", (0, 5));
    frame_painted(&mut rt, 1.0 / 60.0, "select outside 0..5");
    assert_eq!(rt.stats.commits, commits0);
    assert_elided(&rt, card_id, base_hash, "select outside range 0..5");

    set_selection(&mut rt, "outside-text", "hello outside text", (0, 13));
    // Flip `window_focused` directly (avoiding `window_focus()`'s `commit.dirty = true` for
    // active selections in `wakes.rs`) to exercise non-commit scoped `paint_hash` elision.
    rt.core_mut().host.window_focused = Some(false);
    frame_painted(&mut rt, 1.0 / 60.0, "select outside window blur");
    assert_eq!(rt.stats.commits, commits0);
    assert_elided(&rt, card_id, base_hash, "select outside window blur");
    rt.core_mut().host.window_focused = Some(true);
    rt.core_mut().select_step(SelEvent::Clear);
    frame_painted(&mut rt, 1.0 / 60.0, "select outside clear");
    assert_eq!(rt.stats.commits, commits0);
    assert_elided(&rt, card_id, base_hash, "select outside clear");

    // 5. Marks on an unrelated sibling preserve Elide.
    rt.commit.defaults.marks = std::rc::Rc::from([TextMark::new(outside_text_path, 0..5, "hello")]);
    frame_painted(&mut rt, 1.0 / 60.0, "mark outside add");
    assert_eq!(rt.stats.commits, commits0);
    assert_elided(&rt, card_id, base_hash, "mark outside add");
    rt.commit.defaults.marks = std::rc::Rc::from([]);
    frame_painted(&mut rt, 1.0 / 60.0, "mark outside clear");
    assert_elided(&rt, card_id, base_hash, "mark outside clear");

    // 6. Caret-browsing focus + blink transitions outside preserve Elide.
    rt.set_focus(Some(outside_caret_path), true);
    frame_painted(&mut rt, 0.0, "caret browse outside focus");
    assert_eq!(rt.focused_key().as_deref(), Some("outside-caret"));
    assert!(rt.edit.caret_blink.is_visible());
    assert_elided(&rt, card_id, base_hash, "caret browse outside focus");
    for _ in 0..11 {
        frame_painted(&mut rt, 0.05, "caret browse outside tick off");
    }
    assert!(!rt.edit.caret_blink.is_visible(), "outside caret blinked off");
    assert_elided(&rt, card_id, base_hash, "caret browse outside blink off");
    for _ in 0..10 {
        frame_painted(&mut rt, 0.05, "caret browse outside tick on");
    }
    assert!(rt.edit.caret_blink.is_visible(), "outside caret blinked on");
    assert_elided(&rt, card_id, base_hash, "caret browse outside blink on");

    // 7. `input_scroll` on an unrelated sibling input preserves Elide.
    rt.edit.input_scroll.insert(outside_input_path, 24.0);
    frame_painted(&mut rt, 1.0 / 60.0, "input_scroll outside");
    assert_eq!(rt.stats.commits, commits0);
    assert_elided(&rt, card_id, base_hash, "input_scroll outside");
}

#[test]
fn ancestor_scroll_preserves_elide_for_cached_card() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("outer-scroll")
            .size(200.0, 120.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                el().size(200.0, 500.0).child(
                    el().key("card")
                        .absolute(10.0, 60.0)
                        .size(80.0, 32.0)
                        .cache()
                        .fill(PANEL)
                        .child(el().size(30.0, 16.0).fill(ACCENT)),
                ),
            )
    }
    let mut rt = Runtime::new((), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.set_wheel_glide(false);
    rt.frame(0.0);
    let card_id = node_id(&rt, "card");
    let card_i = node_idx(&rt, "card");
    let y0 = rt.paint.drawn[card_i][1];
    let base_hash = arm_elide(&mut rt, card_id);
    let commits0 = rt.stats.commits;

    rt.wheel(100.0, 60.0, -30.0);
    frame_painted(&mut rt, 1.0 / 60.0, "ancestor scroll");
    assert_eq!(rt.stats.commits, commits0);
    assert!((rt.paint.drawn[card_i][1] - (y0 - 30.0)).abs() < 1e-3, "card translated upward on ancestor scroll");
    assert_elided(&rt, card_id, base_hash, "ancestor scroll must preserve Elide");
}

#[test]
fn inside_hover_press_and_ancestor_press_color_invalidate_accurately() {
    fn view(cached: &bool, _: &mut Cx<bool>) -> El {
        let mut card = el()
            .key("card")
            .absolute(10.0, 10.0)
            .size(80.0, 40.0)
            .fill(PANEL)
            .child(
                el().key("inner-btn")
                    .size(60.0, 28.0)
                    .fill(ACCENT)
                    .hover_fill(GREEN)
                    .press_fill(RED)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .press_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(|_: &mut bool, tx: &mut Tx| tx.live_only()),
            );
        if *cached {
            card = card.cache();
        }
        let mut label = text("tint")
            .key("press-card")
            .font(TextStyle::new(14.0, 400.0))
            .color(WHITE);
        if *cached {
            label = label.cache();
        }
        let press_parent = el()
            .key("press-parent")
            .absolute(110.0, 10.0)
            .size(80.0, 40.0)
            .fill(PANEL)
            .press_color(GOLD)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(|_: &mut bool, tx: &mut Tx| tx.live_only())
            .child(label);
        el().size(200.0, 60.0).fill(BG).child(card).child(press_parent)
    }

    let mut rt_c = Runtime::new(true, view, (200.0, 60.0), Env::new(true, 1.0));
    let mut rt_u = Runtime::new(false, view, (200.0, 60.0), Env::new(true, 1.0));
    rt_c.check_live_only(false);
    rt_u.check_live_only(false);
    rt_c.frame(0.0);
    rt_u.frame(0.0);
    let card_id = node_id(&rt_c, "card");
    let press_card_id = node_id(&rt_c, "press-card");
    let commits0 = rt_c.stats.commits;

    // Hover inner-btn: `card` invalidates, `press-card` elides.
    arm_elide(&mut rt_c, card_id);
    let press_hash = arm_elide(&mut rt_c, press_card_id);
    rt_c.pointer_move(30.0, 24.0);
    rt_u.pointer_move(30.0, 24.0);
    frame_painted(&mut rt_c, 1.0 / 60.0, "hover inside card");
    rt_u.frame(1.0 / 60.0);
    assert_eq!(rt_c.stats.commits, commits0);
    assert_repainted(&rt_c, card_id, "hover inside card");
    assert_elided(&rt_c, press_card_id, press_hash, "sibling press-card stays elided");

    // Press inner-btn -> invalidates again.
    arm_elide(&mut rt_c, card_id);
    rt_c.pointer_down(30.0, 24.0);
    rt_u.pointer_down(30.0, 24.0);
    frame_painted(&mut rt_c, 1.0 / 60.0, "press inside card");
    rt_u.frame(1.0 / 60.0);
    assert_eq!(rt_c.stats.commits, commits0);
    assert_repainted(&rt_c, card_id, "press inside card");

    // Release and compare full-window CPU pixels against uncached reference.
    rt_c.pointer_up(30.0, 24.0);
    rt_u.pointer_up(30.0, 24.0);
    rt_c.text.atlas.resident_caches.clear();
    frame_painted(&mut rt_c, 1.0 / 60.0, "release inside card");
    rt_u.frame(1.0 / 60.0);
    assert_pixels_eq(&render_cpu(&rt_c, 200, 60), &render_cpu(&rt_u, 200, 60), 200, "pixels match after inside press/release");

    // Press ancestor `press-parent` (`press_color`): nested `press-card` invalidates, `card` elides.
    rt_c.pointer_move(140.0, 24.0);
    rt_u.pointer_move(140.0, 24.0);
    frame_painted(&mut rt_c, 1.0 / 60.0, "hover press-parent");
    rt_u.frame(1.0 / 60.0);
    let card_hash = arm_elide(&mut rt_c, card_id);
    arm_elide(&mut rt_c, press_card_id);
    rt_c.pointer_down(140.0, 24.0);
    rt_u.pointer_down(140.0, 24.0);
    frame_painted(&mut rt_c, 1.0 / 60.0, "press ancestor press_color");
    rt_u.frame(1.0 / 60.0);
    assert_eq!(rt_c.stats.commits, commits0);
    assert_repainted(&rt_c, press_card_id, "ancestor press_color invalidates nested cache");
    assert_elided(&rt_c, card_id, card_hash, "unrelated card stays elided on sibling press_color");
}

#[test]
fn inside_focus_focus_within_hover_group_focus_and_cross_boundary_focus_invalidate_accurately() {
    fn view(cached: &bool, _: &mut Cx<bool>) -> El {
        let mut card = col()
            .key("card")
            .size(140.0, 96.0)
            .padding(6.0)
            .gap(4.0)
            .fill(PANEL)
            .focus_within_ring(2.0, 0.0, GOLD)
            .focus_within_flat()
            .hover_group_focus()
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .child(
                el().key("in-btn")
                    .size(80.0, 22.0)
                    .focusable(true)
                    .focus_on_press()
                    .fill(ACCENT)
                    .focus_border(WHITE)
                    .border(1.0, BG),
            )
            .child(
                el().key("group-badge")
                    .size(60.0, 14.0)
                    .fill(BG)
                    .group_fill(GREEN)
                    .group_opacity(0.2, 1.0),
            )
            .child(
                el().key("ring-proxy")
                    .size(60.0, 14.0)
                    .fill(BG)
                    .focus_ring_for("ext-target", 2.0, 0.0, RED),
            )
            .child(
                el().key("split-chip")
                    .size(60.0, 14.0)
                    .fill(BG)
                    .group_fill(GOLD)
                    .group_focus_within("split"),
            );
        if *cached {
            card = card.cache();
        }
        let split = row()
            .key("split")
            .hover_group_pointer()
            .size(220.0, 96.0)
            .child(card)
            .child(el().key("split-sib").size(60.0, 24.0).focusable(true).fill(PANEL));
        col()
            .size(260.0, 160.0)
            .fill(BG)
            .gap(8.0)
            .child(split)
            .child(
                row()
                    .gap(6.0)
                    .child(el().key("ext-target").size(60.0, 24.0).focusable(true).fill(PANEL))
                    .child(el().key("other-a").size(60.0, 24.0).focusable(true).fill(PANEL))
                    .child(el().key("other-b").size(60.0, 24.0).focusable(true).fill(PANEL)),
            )
    }

    let mut rt_c = Runtime::new(true, view, (260.0, 160.0), Env::new(true, 1.0));
    let mut rt_u = Runtime::new(false, view, (260.0, 160.0), Env::new(true, 1.0));
    rt_c.set_full_keyboard_access(true);
    rt_u.set_full_keyboard_access(true);
    rt_c.frame(0.0);
    rt_u.frame(0.0);
    let card_id = node_id(&rt_c, "card");
    let commits0 = rt_c.stats.commits;

    let step_expect_repaint = |rt_c: &mut Runtime<bool>, rt_u: &mut Runtime<bool>, key: &str, kb: bool, label: &str| {
        arm_elide(rt_c, card_id);
        let p_c = node_path(rt_c, key);
        let p_u = node_path(rt_u, key);
        rt_c.set_focus(Some(p_c), kb);
        rt_u.set_focus(Some(p_u), kb);
        assert_eq!(rt_c.focused_key().as_deref(), Some(key), "{label}: focus target");
        assert_eq!(rt_c.kbd.focus.keyboard(), kb, "{label}: keyboard modality");
        frame_painted(rt_c, 1.0 / 60.0, label);
        rt_u.frame(1.0 / 60.0);
        assert_eq!(rt_c.stats.commits, commits0, "{label}: 0 commits");
        assert_repainted(rt_c, card_id, label);
        assert_pixels_eq(&render_cpu(rt_c, 260, 160), &render_cpu(rt_u, 260, 160), 260, &format!("{label}: pixel parity"));
    };

    // 1. Pointer focus inside `card` -> triggers `focus_within_ring` + `focus_within_flat`.
    step_expect_repaint(&mut rt_c, &mut rt_u, "in-btn", false, "pointer focus_within inside card");
    // 2. Keyboard focus inside `card` -> triggers `focus_border` + `hover_group_focus` (`group-badge`).
    step_expect_repaint(&mut rt_c, &mut rt_u, "in-btn", true, "keyboard focus + hover_group_focus inside card");
    // 3. Return to unrelated `other-a` so each cross-boundary case enters cleanly from rest.
    step_expect_repaint(&mut rt_c, &mut rt_u, "other-a", true, "leave in-btn to other-a");
    // 4. Keyboard focus on `split-sib` outside `card` -> lights `split-chip` via `group_focus_within("split")`.
    step_expect_repaint(&mut rt_c, &mut rt_u, "split-sib", true, "group_focus_within outside sibling");
    step_expect_repaint(&mut rt_c, &mut rt_u, "other-a", true, "leave split-sib to other-a");
    // 5. Keyboard focus on `ext-target` outside `card` -> lights `ring-proxy` via `focus_ring_for("ext-target")`.
    step_expect_repaint(&mut rt_c, &mut rt_u, "ext-target", true, "focus_ring_for outside target");
    step_expect_repaint(&mut rt_c, &mut rt_u, "other-a", true, "leave focus_ring_for to other-a");

    // 6. Moving between unrelated `other-a` and `other-b` preserves `RasterPass::Elide`.
    let base_hash = arm_elide(&mut rt_c, card_id);
    let p_b = node_path(&rt_c, "other-b");
    rt_c.set_focus(Some(p_b), true);
    frame_painted(&mut rt_c, 1.0 / 60.0, "unrelated other-a -> other-b");
    assert_eq!(rt_c.stats.commits, commits0);
    assert_elided(&rt_c, card_id, base_hash, "unrelated other-a -> other-b preserves Elide");
}

#[test]
fn cached_child_inheriting_ancestor_focus_fill_invalidates_on_owner_focus() {
    fn view(cached: &bool, _: &mut Cx<bool>) -> El {
        let mut inner = el().key("inner-card").size(50.0, 24.0).fill(PANEL).focus_fill(GREEN);
        if *cached {
            inner = inner.cache();
        }
        row()
            .size(180.0, 40.0)
            .fill(BG)
            .gap(8.0)
            .child(el().key("owner").size(60.0, 30.0).focusable(true).child(inner))
            .child(el().key("sib-a").size(40.0, 30.0).focusable(true).fill(PANEL))
            .child(el().key("sib-b").size(40.0, 30.0).focusable(true).fill(PANEL))
    }

    let mut rt_c = Runtime::new(true, view, (180.0, 40.0), Env::new(true, 1.0));
    let mut rt_u = Runtime::new(false, view, (180.0, 40.0), Env::new(true, 1.0));
    rt_c.set_full_keyboard_access(true);
    rt_u.set_full_keyboard_access(true);
    rt_c.frame(0.0);
    rt_u.frame(0.0);
    let inner_id = node_id(&rt_c, "inner-card");

    // Unrelated sibling focus keeps `inner-card` elided.
    let base_hash = arm_elide(&mut rt_c, inner_id);
    let p_a = node_path(&rt_c, "sib-a");
    rt_c.set_focus(Some(p_a), true);
    frame_painted(&mut rt_c, 1.0 / 60.0, "focus sib-a");
    assert_elided(&rt_c, inner_id, base_hash, "sib-a keeps inner-card elided");

    // Focusing enclosing `owner` outside `inner-card` invalidates `inner-card`'s `focus_fill`.
    let p_own_c = node_path(&rt_c, "owner");
    let p_own_u = node_path(&rt_u, "owner");
    rt_c.set_focus(Some(p_own_c), true);
    rt_u.set_focus(Some(p_own_u), true);
    frame_painted(&mut rt_c, 1.0 / 60.0, "focus enclosing owner");
    rt_u.frame(1.0 / 60.0);
    assert_repainted(&rt_c, inner_id, "owner focus invalidates nested focus_fill cache");
    assert_pixels_eq(&render_cpu(&rt_c, 180, 40), &render_cpu(&rt_u, 180, 40), 180, "owner focus_fill pixel parity");
}

#[test]
fn inside_vertical_and_horizontal_scroll_invalidate_accurately() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    fn view(cached: &bool, _: &mut Cx<bool>) -> El {
        let mut card = row()
            .key("card")
            .size(180.0, 80.0)
            .gap(8.0)
            .fill(PANEL)
            .child(
                col()
                    .key("in-scroll-y")
                    .size(80.0, 80.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .size(80.0, 160.0)
                            .child(el().size(80.0, 40.0).fill(ACCENT))
                            .child(el().size(80.0, 120.0).fill(RED)),
                    ),
            )
            .child(
                row()
                    .key("in-scroll-x")
                    .size(80.0, 80.0)
                    .scroll_x()
                    .child(
                        row()
                            .size(160.0, 80.0)
                            .child(el().size(40.0, 80.0).fill(GREEN))
                            .child(el().size(120.0, 80.0).fill(GOLD)),
                    ),
            );
        if *cached {
            card = card.cache();
        }
        row()
            .size(280.0, 80.0)
            .fill(BG)
            .child(card)
            .child(
                col()
                    .key("out-scroll")
                    .size(80.0, 80.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().size(80.0, 200.0).fill(PANEL)),
            )
    }

    let mut rt_c = Runtime::new(true, view, (280.0, 80.0), Env::new(true, 1.0));
    let mut rt_u = Runtime::new(false, view, (280.0, 80.0), Env::new(true, 1.0));
    rt_c.set_wheel_glide(false);
    rt_u.set_wheel_glide(false);
    rt_c.frame(0.0);
    rt_u.frame(0.0);
    let card_id = node_id(&rt_c, "card");
    let commits0 = rt_c.stats.commits;

    // Inner vertical scroll invalidates and matches uncached pixels.
    arm_elide(&mut rt_c, card_id);
    rt_c.wheel(40.0, 40.0, -35.0);
    rt_u.wheel(40.0, 40.0, -35.0);
    frame_painted(&mut rt_c, 1.0 / 60.0, "inner vertical scroll");
    rt_u.frame(1.0 / 60.0);
    assert_eq!(rt_c.stats.commits, commits0);
    assert_repainted(&rt_c, card_id, "inner vertical scroll");
    assert_pixels_eq(&render_cpu(&rt_c, 280, 80), &render_cpu(&rt_u, 280, 80), 280, "inner vertical scroll pixels");

    // Inner horizontal scroll invalidates and matches uncached pixels.
    arm_elide(&mut rt_c, card_id);
    rt_c.wheel_ended();
    rt_u.wheel_ended();
    rt_c.wheel_xy(120.0, 40.0, -35.0, 0.0);
    rt_u.wheel_xy(120.0, 40.0, -35.0, 0.0);
    frame_painted(&mut rt_c, 1.0 / 60.0, "inner horizontal scroll");
    rt_u.frame(1.0 / 60.0);
    assert_eq!(rt_c.stats.commits, commits0);
    assert_repainted(&rt_c, card_id, "inner horizontal scroll");
    assert_pixels_eq(&render_cpu(&rt_c, 280, 80), &render_cpu(&rt_u, 280, 80), 280, "inner horizontal scroll pixels");

    // Sibling scroll outside preserves Elide.
    let base_hash = arm_elide(&mut rt_c, card_id);
    rt_c.wheel(220.0, 40.0, -35.0);
    frame_painted(&mut rt_c, 1.0 / 60.0, "sibling scroll outside");
    assert_elided(&rt_c, card_id, base_hash, "sibling scroll keeps card elided");
}

#[test]
fn inside_selection_marks_caret_blink_and_input_scroll_invalidate_accurately() {
    struct S {
        cached: bool,
        edit: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut card = col()
            .key("card")
            .size(200.0, 96.0)
            .padding(4.0)
            .gap(4.0)
            .fill(PANEL)
            .child(
                text("selectable cached text")
                    .key("in-text")
                    .size(180.0, 24.0)
                    .font(TextStyle::new(14.0, 400.0))
                    .color(WHITE)
                    .selectable(true)
                    .selection_style(SelectionStyle::chromium()),
            )
            .child(
                text("browse cached")
                    .key("in-caret")
                    .size(180.0, 24.0)
                    .font(TextStyle::new(14.0, 400.0))
                    .color(WHITE)
                    .selectable(true)
                    .caret_browsing(true),
            )
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("in-input")
                    .size(160.0, 24.0),
            );
        if s.cached {
            card = card.cache();
        }
        el().size(220.0, 110.0).fill(BG).child(card)
    }

    let make = |cached: bool| {
        let mut rt = Runtime::new(S { cached, edit: TextEdit::default() }, view, (220.0, 110.0), Env::new(true, 1.0));
        rt.set_system_caret_blink(Some((0.5, 0.5)));
        rt.window_focus(true);
        rt.set_live_visible(true);
        rt.frame(0.0);
        rt
    };
    let mut rt_c = make(true);
    let mut rt_u = make(false);
    let card_id = node_id(&rt_c, "card");
    let in_text_path_c = node_path(&rt_c, "in-text");
    let in_text_path_u = node_path(&rt_u, "in-text");
    let in_caret_path_c = node_path(&rt_c, "in-caret");
    let in_caret_path_u = node_path(&rt_u, "in-caret");
    let in_input_path_c = node_path(&rt_c, "in-input");
    let commits0 = rt_c.stats.commits;

    // 1. Selection enter, window blur (inactive `SelectionStyle`), and clear.
    arm_elide(&mut rt_c, card_id);
    set_selection(&mut rt_c, "in-text", "selectable cached text", (0, 6));
    set_selection(&mut rt_u, "in-text", "selectable cached text", (0, 6));
    frame_painted(&mut rt_c, 1.0 / 60.0, "inside selection enter");
    rt_u.frame(1.0 / 60.0);
    assert_eq!(rt_c.stats.commits, commits0);
    assert_repainted(&rt_c, card_id, "inside selection enter");
    assert_pixels_eq(&render_cpu(&rt_c, 220, 110), &render_cpu(&rt_u, 220, 110), 220, "inside selection enter pixels");

    arm_elide(&mut rt_c, card_id);
    rt_c.window_focus(false);
    rt_u.window_focus(false);
    frame_painted(&mut rt_c, 1.0 / 60.0, "inside selection window blur");
    rt_u.frame(1.0 / 60.0);
    assert_repainted(&rt_c, card_id, "inside selection window blur");
    assert_pixels_eq(&render_cpu(&rt_c, 220, 110), &render_cpu(&rt_u, 220, 110), 220, "inside selection inactive pixels");

    arm_elide(&mut rt_c, card_id);
    rt_c.window_focus(true);
    rt_u.window_focus(true);
    rt_c.core_mut().select_step(SelEvent::Clear);
    rt_u.core_mut().select_step(SelEvent::Clear);
    frame_painted(&mut rt_c, 1.0 / 60.0, "inside selection clear");
    rt_u.frame(1.0 / 60.0);
    assert_repainted(&rt_c, card_id, "inside selection clear");
    assert_pixels_eq(&render_cpu(&rt_c, 220, 110), &render_cpu(&rt_u, 220, 110), 220, "inside selection clear pixels");

    // 2. Marks inside `card` invalidate cleanly.
    arm_elide(&mut rt_c, card_id);
    rt_c.commit.defaults.marks = std::rc::Rc::from([TextMark::new(in_text_path_c, 11..17, "cached")]);
    rt_u.commit.defaults.marks = std::rc::Rc::from([TextMark::new(in_text_path_u, 11..17, "cached")]);
    frame_painted(&mut rt_c, 1.0 / 60.0, "inside mark add");
    frame_painted(&mut rt_u, 1.0 / 60.0, "inside mark add uncached");
    assert_repainted(&rt_c, card_id, "inside mark add");
    assert_pixels_eq(&render_cpu(&rt_c, 220, 110), &render_cpu(&rt_u, 220, 110), 220, "inside mark pixels");
    rt_c.commit.defaults.marks = std::rc::Rc::from([]);
    rt_u.commit.defaults.marks = std::rc::Rc::from([]);
    frame_painted(&mut rt_c, 1.0 / 60.0, "inside mark clear");
    frame_painted(&mut rt_u, 1.0 / 60.0, "inside mark clear uncached");

    // 3. Caret-browsing focus, blink off/on, and window blur -> refocus re-arming blink.
    arm_elide(&mut rt_c, card_id);
    rt_c.set_focus(Some(in_caret_path_c), true);
    rt_u.set_focus(Some(in_caret_path_u), true);
    frame_painted(&mut rt_c, 0.0, "inside caret browse focus");
    frame_painted(&mut rt_u, 0.0, "inside caret browse focus uncached");
    assert_repainted(&rt_c, card_id, "inside caret browse focus");
    assert!(rt_c.edit.caret_blink.is_visible());
    assert_pixels_eq(&render_cpu(&rt_c, 220, 110), &render_cpu(&rt_u, 220, 110), 220, "inside caret visible pixels");

    for _ in 0..11 {
        frame_painted(&mut rt_c, 0.05, "inside caret blink tick off");
        frame_painted(&mut rt_u, 0.05, "inside caret blink tick off uncached");
    }
    assert!(!rt_c.edit.caret_blink.is_visible(), "inside caret blinked off");
    assert_pixels_eq(&render_cpu(&rt_c, 220, 110), &render_cpu(&rt_u, 220, 110), 220, "inside caret hidden pixels");

    for _ in 0..10 {
        frame_painted(&mut rt_c, 0.05, "inside caret blink tick on");
        frame_painted(&mut rt_u, 0.05, "inside caret blink tick on uncached");
    }
    assert!(rt_c.edit.caret_blink.is_visible(), "inside caret blinked back on");
    assert_pixels_eq(&render_cpu(&rt_c, 220, 110), &render_cpu(&rt_u, 220, 110), 220, "inside caret re-visible pixels");

    // Window blur deactivates blink so `card` caches solid; refocus must invalidate to re-arm blink.
    rt_c.window_focus(false);
    frame_painted(&mut rt_c, 1.0 / 60.0, "caret blur deactivate");
    frame_painted(&mut rt_c, 1.0 / 60.0, "caret blur seal solid raster");
    arm_elide(&mut rt_c, card_id);
    rt_c.window_focus(true);
    frame_painted(&mut rt_c, 1.0 / 60.0, "caret refocus re-arms blink");
    assert_repainted(&rt_c, card_id, "window refocus must re-arm cached caret_browse blink");
    assert!(rt_c.edit.caret_blink.is_target_node(node_id(&rt_c, "in-caret")));

    // 4. `input_scroll` on an unfocused single-line input inside `card` invalidates `card`.
    rt_c.set_focus(None, false);
    rt_c.core_mut().select_step(SelEvent::Clear);
    frame_painted(&mut rt_c, 1.0 / 60.0, "blur before input_scroll");
    frame_painted(&mut rt_c, 1.0 / 60.0, "seal raster before input_scroll");
    arm_elide(&mut rt_c, card_id);
    rt_c.edit.input_scroll.insert(in_input_path_c, 18.0);
    frame_painted(&mut rt_c, 1.0 / 60.0, "inside input_scroll");
    assert_repainted(&rt_c, card_id, "inside input_scroll invalidates cache");
}

#[test]
fn global_live_layout_gen_theme_and_scale_still_invalidate_cached_subtree() {
    struct S {
        w: Live<f32>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let pane = col()
            .key("pane")
            .w(100.0)
            .h(48.0)
            .live_width(&s.w)
            .child(
                el().key("card")
                    .w_full()
                    .h_full()
                    .cache()
                    .fill(Color { r: 0.2, g: 0.3, b: 0.5, a: 0.8 })
                    .system_material(SystemMaterial::Popover),
            );
        row().size(240.0, 60.0).child(pane)
    }
    let mut rt = Runtime::new(S { w: Live::new(100.0) }, view, (240.0, 60.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    rt.paint.set_native_materials(false);
    rt.frame(0.0);
    let card_id = node_id(&rt, "card");

    // 1. `live_layout_gen` (Wave 10c #4346) invalidates without a commit.
    let commits0 = rt.stats.commits;
    arm_elide(&mut rt, card_id);
    rt.state.w.set(160.0);
    frame_painted(&mut rt, 1.0 / 60.0, "live_layout_gen resize");
    assert_eq!(rt.stats.commits, commits0);
    assert_repainted(&rt, card_id, "live_layout_gen change invalidates cache");

    // 2. `env.system_dark` (theme) change invalidates cached fallback material without a commit.
    arm_elide(&mut rt, card_id);
    rt.env.system_dark = false;
    frame_painted(&mut rt, 1.0 / 60.0, "system_dark theme flip");
    assert_repainted(&rt, card_id, "system_dark theme flip invalidates cache");

    // 3. `env.scale` change invalidates cached layer.
    arm_elide(&mut rt, card_id);
    rt.env.scale = 2.0;
    frame_painted(&mut rt, 1.0 / 60.0, "scale change");
    assert_repainted(&rt, card_id, "scale change invalidates cache");
}

#[test]
fn tall_cached_text_root_elides_on_ancestor_scroll_without_blank_newly_exposed_lines() {
    fn view(cached: &bool, _: &mut Cx<bool>) -> El {
        let lines = (1..=16).map(|n| format!("Line {n:02} content")).collect::<Vec<_>>().join("\n");
        let mut t = text(lines)
            .key("tall-text")
            .size(160.0, 320.0)
            .fill(PANEL)
            .font(TextStyle::new(14.0, 400.0).lh(20.0))
            .color(WHITE);
        if *cached {
            t = t.cache();
        }
        col()
            .key("scroller")
            .size(160.0, 100.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(col().size(160.0, 320.0).child(t))
    }

    let mut rt_c = Runtime::new(true, view, (160.0, 100.0), Env::new(true, 1.0));
    let mut rt_u = Runtime::new(false, view, (160.0, 100.0), Env::new(true, 1.0));
    rt_c.set_wheel_glide(false);
    rt_u.set_wheel_glide(false);
    rt_c.frame(0.0);
    rt_u.frame(0.0);

    let text_id = node_id(&rt_c, "tall-text");
    let scroller_id = node_id(&rt_c, "scroller");
    let mut painter = CpuPainter::new(1);
    let mut buf_c = vec![0u8; 160 * 100 * 4];
    let scene0 = CpuScene::new(&rt_c.instances, &rt_c.text.atlas, &rt_c.images, (160, 100), [0.0, 0.0, 0.0, 1.0])
        .srgb_blend(true).spatial_nodes(rt_c.spatial_nodes());
    painter.paint(&scene0, &mut Target::new(&mut buf_c, 160, 100)).expect("frame 0 paint");
    painter.sync_resident_caches(&mut rt_c.text.atlas.resident_caches);
    assert_eq!(painter.layer_cache_stats().misses, 1);

    let base_hash = arm_elide(&mut rt_c, text_id);
    let commits0 = rt_c.stats.commits;

    rt_c.wheel(80.0, 50.0, -180.0);
    rt_u.wheel(80.0, 50.0, -180.0);
    frame_painted(&mut rt_c, 1.0 / 60.0, "tall text ancestor scroll");
    rt_u.frame(1.0 / 60.0);
    assert_eq!(rt_c.stats.commits, commits0);
    assert!(rt_c.scroll.scrolls[&scroller_id].offset >= 179.0, "scroller moved past initial viewport");
    assert_elided(&rt_c, text_id, base_hash, "tall text().cache() elides on ancestor scroll");

    buf_c.fill(0);
    let scene1 = CpuScene::new(&rt_c.instances, &rt_c.text.atlas, &rt_c.images, (160, 100), [0.0, 0.0, 0.0, 1.0])
        .srgb_blend(true).spatial_nodes(rt_c.spatial_nodes());
    painter.paint(&scene1, &mut Target::new(&mut buf_c, 160, 100)).expect("scrolled paint");
    let stats = painter.layer_cache_stats();
    assert_eq!((stats.misses, stats.hits), (1, 1), "elided scroll must reuse frame-0 raster");

    let want = render_cpu(&rt_u, 160, 100);
    let bright_px = want.chunks_exact(4).filter(|px| px[0] > 200 && px[1] > 200 && px[2] > 200).count();
    assert!(bright_px > 50, "expected visible newly exposed glyphs after scroll, found {bright_px}");
    assert_pixels_eq(&buf_c, &want, 160, "scrolled tall text().cache() pixels");
}

#[test]
fn cached_card_with_offscreen_backdrop_blur_or_clip_in_scroll_descendant_renders_live_on_scroll() {
    fn view(cached: &bool, _: &mut Cx<bool>) -> El {
        let mut blur_card = el()
            .key("blur-card")
            .size(160.0, 260.0)
            .fill(BG)
            .child(el().absolute(10.0, 130.0).size(50.0, 100.0).fill(RED))
            .child(el().absolute(60.0, 130.0).size(50.0, 100.0).fill(GOLD))
            .child(
                el().key("blur-child")
                    .absolute(20.0, 150.0)
                    .size(80.0, 60.0)
                    .backdrop_blur(8.0)
                    .fill(Color { r: 1.0, g: 1.0, b: 1.0, a: 0.15 }),
            );
        let mut clip_card = el()
            .key("clip-card")
            .size(40.0, 20.0)
            .child(el().size(40.0, 20.0).clip_rounded(6.0).clip_in_scroll().fill(ACCENT));
        if *cached {
            blur_card = blur_card.cache();
            clip_card = clip_card.cache();
        }
        col()
            .key("scroller")
            .size(160.0, 100.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(col().size(160.0, 280.0).child(blur_card).child(clip_card))
    }

    let mut rt_c = Runtime::new(true, view, (160.0, 100.0), Env::new(true, 1.0));
    let mut rt_u = Runtime::new(false, view, (160.0, 100.0), Env::new(true, 1.0));
    rt_c.set_wheel_glide(false);
    rt_u.set_wheel_glide(false);
    rt_c.frame(0.0);
    rt_u.frame(0.0);

    assert!(rt_c.paint.cache_live_scratch[node_idx(&rt_c, "blur-card")], "backdrop_blur descendant stays live");
    assert!(rt_c.paint.cache_live_scratch[node_idx(&rt_c, "clip-card")], "clip_in_scroll descendant stays live");
    assert!(
        !rt_c.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::BackdropBlur)),
        "off-screen backdrop_blur starts culled"
    );

    rt_c.wheel(80.0, 50.0, -120.0);
    rt_u.wheel(80.0, 50.0, -120.0);
    frame_painted(&mut rt_c, 1.0 / 60.0, "scroll backdrop_blur into view");
    rt_u.frame(1.0 / 60.0);

    assert!(
        rt_c.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::BackdropBlur)),
        "backdrop_blur appears once scrolled into view"
    );
    assert_pixels_eq(&render_cpu(&rt_c, 160, 100), &render_cpu(&rt_u, 160, 100), 160, "scrolled backdrop_blur pixel parity");
}
