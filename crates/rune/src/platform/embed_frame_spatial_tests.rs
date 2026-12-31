//! Regression tests for `EmbedDamage` spatial-node guarding and all-identity partial-damage parity.

#![forbid(unsafe_code)]

use rune_runtime::runtime::paint::spatial::with_spatial_nodes_enabled;

use super::{EmbedDamage, EmbedDamageReport, EmbedDamageTarget, host_step};
use crate::render::{Gpu, KeptDraw, OFFSCREEN_FORMAT, Renderer};
use crate::runtime::RuntimeCore;
use crate::{Color, Cx, El, Env, GrowthSpec, Live, Runtime, ScrollSpec, col, el, row};

const DT: f64 = 1.0 / 60.0;
const BG: Color = Color { r: 0.06, g: 0.07, b: 0.1, a: 1.0 };

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn row_color(i: usize) -> Color {
    let k = (i % 7) as f32;
    rgb(0.18 + 0.10 * k, 0.82 - 0.09 * k, 0.24 + 0.11 * ((i % 5) as f32))
}

fn make_texture(
    device: &rune_gpu::Device,
    size: (u32, u32),
    usage: rune_gpu::TextureUsages,
) -> rune_gpu::Texture {
    device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("embed spatial test target"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage,
        view_formats: &[],
    })
}

fn new_renderer(gpu: &Gpu) -> Renderer {
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(gpu);
    renderer.set_retained_damage_policy(rune_render_core::damaged::RetainedDamagePolicy::Standard);
    renderer
}

fn read_tex(gpu: &Gpu, tex: &rune_gpu::Texture, size: (u32, u32)) -> Vec<u8> {
    let rb = rune_staging::Readback::new(&gpu.device, "embed-spatial-rb", size.0, size.1, 4);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    rb.copy_from(&mut enc, tex);
    gpu.queue.submit([enc.finish()]);
    rb.read(&gpu.device)
}

fn set_scroll_y<S: 'static>(rt: &mut Runtime<S>, key: &str, y: f64) {
    let id = rt
        .core()
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing scroll node {key:?}"))
        .id;
    let st = rt
        .core_mut()
        .scroll
        .scrolls
        .get_mut(&id)
        .unwrap_or_else(|| panic!("missing scroll state {key:?}"));
    st.offset = y;
}

fn draw_embed(
    gpu: &Gpu,
    renderer: &mut Renderer,
    damage: &mut EmbedDamage,
    view: &rune_gpu::TextureView,
    rt_core: &mut RuntimeCore,
    target: EmbedDamageTarget,
) -> (Result<KeptDraw, &'static str>, EmbedDamageReport) {
    damage.prepare(renderer, gpu, rt_core, target);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    let clear = rt_core.clear_color();
    host_step::draw_ui(renderer, gpu, &mut enc, view, rt_core, target.size, clear);
    damage.finish(renderer);
    renderer.submit(&gpu.queue, enc);
    (damage.last_drawn().expect("finish records drawn"), damage.last_report())
}

fn render_fresh(
    gpu: &Gpu,
    usage: rune_gpu::TextureUsages,
    size: (u32, u32),
    rt_core: &mut RuntimeCore,
) -> Vec<u8> {
    let mut fr = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    fr.attach_gpu(gpu);
    let ft = make_texture(&gpu.device, size, usage);
    let fv = ft.create_view(&Default::default());
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    let clear = rt_core.clear_color();
    host_step::draw_ui(&mut fr, gpu, &mut enc, &fv, rt_core, size, clear);
    fr.submit(&gpu.queue, enc);
    read_tex(gpu, &ft, size)
}

fn assert_pixels_eq(actual: &[u8], expected: &[u8], width: u32, label: &str) {
    assert_eq!(actual.len(), expected.len(), "{label}: buffer length mismatch");
    for (idx, (a, b)) in actual.chunks_exact(4).zip(expected.chunks_exact(4)).enumerate() {
        if a != b {
            let x = (idx as u32) % width;
            let y = (idx as u32) / width;
            panic!("{label}: first differing pixel at ({x}, {y}): actual={a:?} expected={b:?}");
        }
    }
}

#[derive(Clone, Copy)]
struct ListScene {
    show_list: bool,
    tick: u32,
}

fn list_view(s: &ListScene, _: &mut Cx<ListScene>) -> El {
    let dot = el()
        .key("dot")
        .size(12.0, 12.0)
        .shrink_by(0.0)
        .fill(if s.tick % 2 == 0 { rgb(0.95, 0.25, 0.25) } else { rgb(0.25, 0.95, 0.45) });
    let mut root = col().w_full().h_full().fill(BG).child(
        row().size(200.0, 20.0).shrink_by(0.0).fill(BG).child(dot),
    );
    if s.show_list {
        let tick = s.tick;
        let list = col().key("list").w_full().growth(GrowthSpec::default()).virtual_rows(
            24,
            32.0,
            |_: &ListScene, i| format!("row-{i}").into(),
            move |_: &ListScene, i| {
                let badge = el()
                    .size(20.0, 20.0)
                    .shrink_by(0.0)
                    .fill(if i == 2 && tick % 2 != 0 { Color::WHITE } else { BG });
                row()
                    .size(200.0, 32.0)
                    .shrink_by(0.0)
                    .gap(8.0)
                    .fill(row_color(i))
                    .child(el().size(24.0, 24.0).shrink_by(0.0).fill(row_color(i + 3)))
                    .child(badge)
            },
        );
        root = root.child(
            col().key("vp").size(200.0, 120.0).shrink_by(0.0).scroll(ScrollSpec::default()).child(list),
        );
    }
    root
}

#[test]
fn embed_damage_virtual_rows_scroll_forces_spatial_whole_and_matches_fresh_pixels() {
    let copy_and_src = rune_gpu::TextureUsages::RENDER_ATTACHMENT
        | rune_gpu::TextureUsages::COPY_DST
        | rune_gpu::TextureUsages::COPY_SRC;
    let blit_and_src = rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC;
    let size = (200u32, 140u32);

    with_spatial_nodes_enabled(true, || {
        for usage in [copy_and_src, blit_and_src] {
            let Some(gpu) = Gpu::test_headless().filter(|g| !g.forces_whole_frames()) else { return };
            let mut renderer = new_renderer(&gpu);
            let mut damage = EmbedDamage::default();
            let tex = make_texture(&gpu.device, size, usage);
            let view = tex.create_view(&Default::default());
            let target = EmbedDamageTarget {
                size,
                format: OFFSCREEN_FORMAT,
                usage,
                swap: 1,
                has_compositor: false,
                has_alpha: false,
            };
            let mut rt = Runtime::new(
                ListScene { show_list: false, tick: 0 },
                list_view,
                (size.0 as f32, size.1 as f32),
                Env::new(true, 1.0),
            );

            // Prime retained damage to Partial before mounting the scrolled virtual_rows list.
            for expected in [
                Err("not armed"),
                Ok(KeptDraw::Whole),
                Ok(KeptDraw::Whole),
                Ok(KeptDraw::Partial),
            ] {
                rt.update(|s, tx| { s.tick += 1; tx.instant(); });
                rt.frame(DT);
                let (drawn, _) = draw_embed(&gpu, &mut renderer, &mut damage, &view, rt.core_mut(), target);
                assert_eq!(drawn, expected);
            }

            // Mount virtual_rows and settle initial viewport.
            rt.update(|s, tx| { s.show_list = true; s.tick += 1; tx.instant(); });
            rt.frame(DT);
            rt.frame(DT);
            assert!(rt.has_non_identity_spatial_nodes(), "mounted virtual_rows must emit non-identity spatial node");
            let (drawn, report) = draw_embed(&gpu, &mut renderer, &mut damage, &view, rt.core_mut(), target);
            assert_eq!(drawn, Err("not armed"));
            assert!(!damage.is_armed());
            assert_eq!(report, EmbedDamageReport { damage_pct: 100, whole_why: Some("spatial") });
            let mut prev_px = read_tex(&gpu, &tex, size);
            assert_eq!(prev_px, render_fresh(&gpu, usage, size, rt.core_mut()));

            // Scroll across multiple offsets while toggling an animated child each frame.
            // Every frame must match a fresh full render with zero torn or sliced rows, and any
            // frame whose spatial hints are missing or request a full redraw must fail closed to
            // `whole_why = Some("spatial")`.
            for y in [30.0, 75.0, 140.0] {
                set_scroll_y(&mut rt, "vp", y);
                rt.update(|s, tx| { s.tick += 1; tx.instant(); });
                rt.frame(DT);
                assert!(rt.has_non_identity_spatial_nodes(), "y={y}: expected non-identity spatial nodes");
                let hints_usable = rt
                    .damage_hints()
                    .is_some_and(|h| h.size == size && h.full_reason.is_none());
                let (drawn, report) = draw_embed(&gpu, &mut renderer, &mut damage, &view, rt.core_mut(), target);
                if !hints_usable {
                    assert_eq!(drawn, Err("not armed"), "y={y} ({usage:?})");
                    assert_eq!(
                        report,
                        EmbedDamageReport { damage_pct: 100, whole_why: Some("spatial") },
                        "y={y} ({usage:?})",
                    );
                }
                assert!(!damage.is_armed(), "y={y} ({usage:?})");
                let px = read_tex(&gpu, &tex, size);
                assert_eq!(px, render_fresh(&gpu, usage, size, rt.core_mut()), "y={y} ({usage:?}) pixel mismatch");
                assert_ne!(px, prev_px, "y={y}: scrolled pixels must change");
                prev_px = px;
            }
        }
    });
}

#[test]
fn embed_damage_non_identity_to_identity_redraws_once_then_resumes_partial() {
    let usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_DST;
    let size = (200u32, 140u32);

    with_spatial_nodes_enabled(true, || {
        let Some(gpu) = Gpu::test_headless_or_noop().filter(|g| !g.forces_whole_frames()) else { return };
        let mut renderer = new_renderer(&gpu);
        let mut damage = EmbedDamage::default();
        let tex = make_texture(&gpu.device, size, usage);
        let view = tex.create_view(&Default::default());
        let target = EmbedDamageTarget {
            size,
            format: OFFSCREEN_FORMAT,
            usage,
            swap: 1,
            has_compositor: false,
            has_alpha: false,
        };
        let mut rt = Runtime::new(
            ListScene { show_list: false, tick: 0 },
            list_view,
            (size.0 as f32, size.1 as f32),
            Env::new(true, 1.0),
        );

        for expected in [Err("not armed"), Ok(KeptDraw::Whole), Ok(KeptDraw::Whole), Ok(KeptDraw::Partial)] {
            rt.update(|s, tx| { s.tick += 1; tx.instant(); });
            rt.frame(DT);
            assert_eq!(draw_embed(&gpu, &mut renderer, &mut damage, &view, rt.core_mut(), target).0, expected);
        }

        // Mount and scroll list so non-identity spatial nodes are active.
        rt.update(|s, tx| { s.show_list = true; s.tick += 1; tx.instant(); });
        rt.frame(DT);
        set_scroll_y(&mut rt, "vp", 48.0);
        rt.frame(DT);
        assert!(rt.has_non_identity_spatial_nodes());
        let (drawn, report) = draw_embed(&gpu, &mut renderer, &mut damage, &view, rt.core_mut(), target);
        assert_eq!(drawn, Err("not armed"));
        assert_eq!(report, EmbedDamageReport { damage_pct: 100, whole_why: Some("spatial") });
        assert!(renderer.has_non_identity_spatial_nodes());

        // Existing non-in-place reasons (such as active straight alpha) are not overwritten with "spatial".
        let alpha_target = EmbedDamageTarget { has_alpha: true, ..target };
        rt.update(|s, tx| { s.tick += 1; tx.instant(); });
        rt.frame(DT);
        let (_, alpha_report) = draw_embed(&gpu, &mut renderer, &mut damage, &view, rt.core_mut(), alpha_target);
        assert_eq!(alpha_report, EmbedDamageReport { damage_pct: 100, whole_why: Some("not in place") });

        // Unmount list: non-identity -> identity forces exactly one clean "spatial" whole redraw.
        rt.update(|s, tx| { s.show_list = false; s.tick += 1; tx.instant(); });
        rt.frame(DT);
        assert!(!rt.has_non_identity_spatial_nodes());
        let (drawn, report) = draw_embed(&gpu, &mut renderer, &mut damage, &view, rt.core_mut(), target);
        assert_eq!(drawn, Err("not armed"));
        assert_eq!(report, EmbedDamageReport { damage_pct: 100, whole_why: Some("spatial") });
        assert!(!renderer.has_active_spatial_nodes());
        assert!(!renderer.has_non_identity_spatial_nodes());

        // Next frame catches up Whole, then resumes Partial.
        rt.update(|s, tx| { s.tick += 1; tx.instant(); });
        rt.frame(DT);
        assert_eq!(draw_embed(&gpu, &mut renderer, &mut damage, &view, rt.core_mut(), target).0, Ok(KeptDraw::Whole));
        rt.update(|s, tx| { s.tick += 1; tx.instant(); });
        rt.frame(DT);
        let (drawn, report) = draw_embed(&gpu, &mut renderer, &mut damage, &view, rt.core_mut(), target);
        assert_eq!(drawn, Ok(KeptDraw::Partial));
        assert_eq!(report.whole_why, None);
    });
}

#[test]
fn embed_damage_all_identity_spatial_nodes_with_cached_layer_stays_partial() {
    struct State {
        spacer_w: Live<f32>,
        badge_op: f32,
        tick: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let pane = col()
            .key("pane")
            .size(80.0, 60.0)
            .shrink_by(0.0)
            .fill(rgb(0.2, 0.5, 0.8))
            .paint_contained_self()
            .child(el().size(40.0, 20.0).fill(rgb(0.9, 0.9, 0.9)));
        let cached = el()
            .key("cached")
            .size(60.0, 40.0)
            .shrink_by(0.0)
            .fill(rgb(0.3, 0.4, 0.5))
            .cache()
            .child(el().size(20.0, 20.0).fill(rgb(0.8, 0.8, 0.2)));
        let badge = el()
            .key("badge")
            .size(20.0, 20.0)
            .shrink_by(0.0)
            .opacity(s.badge_op)
            .fill(if s.tick % 2 == 0 { rgb(0.9, 0.2, 0.2) } else { rgb(0.2, 0.9, 0.3) });
        col()
            .size(320.0, 160.0)
            .fill(BG)
            .child(
                row()
                    .size(320.0, 80.0)
                    .shrink_by(0.0)
                    .child(el().w(0.0).h_full().shrink_by(0.0).live_width(&s.spacer_w))
                    .child(pane),
            )
            .child(row().size(320.0, 60.0).gap(16.0).shrink_by(0.0).child(cached).child(badge))
    }

    let usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_DST;
    let size = (320u32, 160u32);

    with_spatial_nodes_enabled(true, || {
        let Some(gpu) = Gpu::test_headless_or_noop().filter(|g| !g.forces_whole_frames()) else { return };
        let mut renderer = new_renderer(&gpu);
        let mut damage = EmbedDamage::default();
        let tex = make_texture(&gpu.device, size, usage);
        let view_tex = tex.create_view(&Default::default());
        let target = EmbedDamageTarget {
            size,
            format: OFFSCREEN_FORMAT,
            usage,
            swap: 1,
            has_compositor: false,
            has_alpha: false,
        };
        let mut rt = Runtime::new(
            State { spacer_w: Live::new(0.0), badge_op: 0.2, tick: 0 },
            view,
            (size.0 as f32, size.1 as f32),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.set_paint_keep_copies(true);
        rt.core_mut().wall_start = Some(crate::time::now());

        // Prime EmbedDamage to Partial before promoting `pane`.
        rt.frame(0.0);
        assert_eq!(draw_embed(&gpu, &mut renderer, &mut damage, &view_tex, rt.core_mut(), target).0, Err("not armed"));
        for expected in [Ok(KeptDraw::Whole), Ok(KeptDraw::Whole), Ok(KeptDraw::Partial)] {
            rt.update(|s, tx| { s.tick += 1; tx.instant(); });
            rt.frame(DT);
            assert_eq!(draw_embed(&gpu, &mut renderer, &mut damage, &view_tex, rt.core_mut(), target).0, expected);
        }

        // Start opacity tween, then promote `pane` with an all-identity SpatialNode alongside El::cache.
        let tween = rune_motion::Curve::tween(0.4, rune_motion::Easing::LINEAR);
        rt.update(|s, tx| { s.badge_op = 0.9; tx.motion_curve(tween); });
        rt.frame(DT);
        let (warmup_res, _) = draw_embed(&gpu, &mut renderer, &mut damage, &view_tex, rt.core_mut(), target);
        assert!(warmup_res.is_ok(), "warmup draw failed: {warmup_res:?}");

        rt.state.spacer_w.set(24.0);
        rt.frame(DT);
        assert!(rt.spatial_nodes().len() > 1, "expected promoted RigidTranslate spatial node");
        assert!(!rt.has_non_identity_spatial_nodes(), "promotion frame must hold only IDENTITY nodes");
        assert!(rt.has_layer_effects_in_chunks(), "El::cache must keep flat prepare_ui fallback");
        let (drawn, report) = draw_embed(&gpu, &mut renderer, &mut damage, &view_tex, rt.core_mut(), target);
        assert!(!renderer.has_active_spatial_nodes(), "all-identity table must stay cleared after draw_ui");
        assert_ne!(report.whole_why, Some("spatial"));
        assert_eq!(drawn, Ok(KeptDraw::Partial));

        for step in 0..3 {
            let patched = rt
                .core_mut()
                .loop_step(DT)
                .unwrap_or_else(|why| panic!("step {step}: expected loop_step Ok, got Err({why})"));
            assert!(!patched.is_empty());
            assert!(rt.spatial_nodes().len() > 1);
            assert!(!rt.has_non_identity_spatial_nodes());
            let (drawn, report) = draw_embed(&gpu, &mut renderer, &mut damage, &view_tex, rt.core_mut(), target);
            assert!(!renderer.has_active_spatial_nodes(), "step {step}: draw_ui must not re-activate identity table");
            assert_eq!(drawn, Ok(KeptDraw::Partial), "step {step}: expected Partial");
            assert_eq!(report.whole_why, None, "step {step}: expected whole_why = None");
        }
    });
}

#[test]
fn embed_damage_scrolled_scroller_stays_partial_on_local_update_and_matches_fresh_pixels() {
    #[derive(Clone, Copy)]
    struct ShelfScene {
        focused: usize,
    }

    fn shelf_view(s: &ShelfScene, _: &mut Cx<ShelfScene>) -> El {
        let shelves = (0..8usize).map(|r| {
            let cards = (0..6usize).map(|c| {
                let idx = r * 6 + c;
                let fill = if idx == s.focused {
                    rgb(0.95, 0.78, 0.18)
                } else {
                    row_color(idx)
                };
                el()
                    .key(format!("card-{r}-{c}"))
                    .size(56.0, 36.0)
                    .shrink_by(0.0)
                    .fill(fill)
            });
            row()
                .key(format!("shelf-{r}"))
                .size(280.0, 44.0)
                .shrink_by(0.0)
                .scroll_x()
                .child(row().gap(12.0).children(cards))
        });
        col().w_full().h_full().fill(BG).child(
            col()
                .key("page")
                .size(320.0, 240.0)
                .shrink_by(0.0)
                .scroll(ScrollSpec::default())
                .child(col().w_full().gap(8.0).padding(12.0).children(shelves)),
        )
    }

    let copy_and_src = rune_gpu::TextureUsages::RENDER_ATTACHMENT
        | rune_gpu::TextureUsages::COPY_DST
        | rune_gpu::TextureUsages::COPY_SRC;
    let blit_and_src = rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC;
    let size = (320u32, 240u32);

    with_spatial_nodes_enabled(true, || {
        for usage in [copy_and_src, blit_and_src] {
            let Some(gpu) = Gpu::test_headless().filter(|g| !g.forces_whole_frames()) else { return };
            let mut renderer = new_renderer(&gpu);
            let mut damage = EmbedDamage::default();
            let tex = make_texture(&gpu.device, size, usage);
            let view = tex.create_view(&Default::default());
            let target = EmbedDamageTarget {
                size,
                format: OFFSCREEN_FORMAT,
                usage,
                swap: 1,
                has_compositor: false,
                has_alpha: false,
            };
            let mut rt = Runtime::new(
                ShelfScene { focused: 12 },
                shelf_view,
                (size.0 as f32, size.1 as f32),
                Env::new(true, 1.0),
            );
            rt.set_paint_keep_copies(true);

            // Initial frame at y = 0 (already mounts the scroller's spatial clip node and seeds
            // the spatial-hint baseline), then scroll away from the origin.
            rt.frame(DT);
            let (init_drawn, init_report) =
                draw_embed(&gpu, &mut renderer, &mut damage, &view, rt.core_mut(), target);
            assert_eq!(init_drawn, Err("not armed"));
            assert_eq!(init_report.damage_pct, 100);
            assert_pixels_eq(
                &read_tex(&gpu, &tex, size),
                &render_fresh(&gpu, usage, size, rt.core_mut()),
                size.0,
                &format!("init ({usage:?})"),
            );

            set_scroll_y(&mut rt, "page", 64.0);
            rt.frame(DT);
            assert!(rt.has_non_identity_spatial_nodes(), "scrolled page must emit non-identity spatial node");
            let (drawn, report) = draw_embed(&gpu, &mut renderer, &mut damage, &view, rt.core_mut(), target);
            assert!(
                drawn.is_ok() || report.damage_pct == 100,
                "unexpected first scroll outcome ({usage:?}): {drawn:?} {report:?}",
            );
            assert_pixels_eq(
                &read_tex(&gpu, &tex, size),
                &render_fresh(&gpu, usage, size, rt.core_mut()),
                size.0,
                &format!("scroll y=64 ({usage:?})"),
            );

            // Move the focused card sideways along shelf 2 while the page stays scrolled.
            let mut saw_partial = false;
            let mut trace = Vec::new();
            for (step, next_focus) in [13usize, 14, 15, 14, 13].into_iter().enumerate() {
                rt.update(|s, tx| { s.focused = next_focus; tx.instant(); });
                rt.frame(DT);
                assert!(rt.has_non_identity_spatial_nodes(), "step {step}: expected non-identity spatial node");
                let (drawn, report) = draw_embed(&gpu, &mut renderer, &mut damage, &view, rt.core_mut(), target);
                trace.push((step, drawn, report));
                assert_ne!(report.whole_why, Some("spatial"), "step {step} ({usage:?}): {drawn:?} {report:?}");
                if drawn == Ok(KeptDraw::Partial) {
                    assert_eq!(report.whole_why, None, "step {step} ({usage:?})");
                    assert!(report.damage_pct < 60, "step {step} ({usage:?}): expected small damage, got {report:?}");
                    saw_partial = true;
                }
                assert_pixels_eq(
                    &read_tex(&gpu, &tex, size),
                    &render_fresh(&gpu, usage, size, rt.core_mut()),
                    size.0,
                    &format!("step {step} ({usage:?}, {drawn:?}, {report:?})"),
                );
            }
            assert!(saw_partial, "expected partial redraw while scrolled ({usage:?}): {trace:?}");

            // Scroll further down and move focus again; every frame stays pixel-exact and resumes
            // partial redraw without pinning to `whole_why = Some("spatial")`.
            set_scroll_y(&mut rt, "page", 120.0);
            rt.frame(DT);
            let (scroll_drawn, scroll_report) =
                draw_embed(&gpu, &mut renderer, &mut damage, &view, rt.core_mut(), target);
            assert!(
                scroll_drawn.is_ok() || scroll_report.damage_pct == 100,
                "unexpected second scroll outcome: {scroll_drawn:?} {scroll_report:?}",
            );
            assert_pixels_eq(
                &read_tex(&gpu, &tex, size),
                &render_fresh(&gpu, usage, size, rt.core_mut()),
                size.0,
                &format!("scroll y=120 ({usage:?})"),
            );

            let mut saw_partial_after_scroll = false;
            let mut trace2 = Vec::new();
            for next_focus in [19usize, 20, 21, 20] {
                rt.update(|s, tx| { s.focused = next_focus; tx.instant(); });
                rt.frame(DT);
                let (drawn, report) = draw_embed(&gpu, &mut renderer, &mut damage, &view, rt.core_mut(), target);
                trace2.push((next_focus, drawn, report));
                assert_ne!(report.whole_why, Some("spatial"), "focus {next_focus} ({usage:?}): {report:?}");
                if drawn == Ok(KeptDraw::Partial) {
                    assert_eq!(report.whole_why, None);
                    assert!(report.damage_pct < 60, "focus {next_focus} ({usage:?}): {report:?}");
                    saw_partial_after_scroll = true;
                }
                assert_pixels_eq(
                    &read_tex(&gpu, &tex, size),
                    &render_fresh(&gpu, usage, size, rt.core_mut()),
                    size.0,
                    &format!("focus {next_focus} ({usage:?}, {drawn:?}, {report:?})"),
                );
            }
            assert!(
                saw_partial_after_scroll,
                "expected partial redraw after second scroll ({usage:?}): {trace2:?}",
            );
        }
    });
}

#[test]
fn embed_damage_scrolled_list_with_cached_layer_still_forces_spatial_whole() {
    #[derive(Clone, Copy)]
    struct CachedListScene {
        tick: u32,
    }

    fn cached_list_view(s: &CachedListScene, _: &mut Cx<CachedListScene>) -> El {
        let cached = el()
            .key("cached")
            .size(40.0, 20.0)
            .shrink_by(0.0)
            .fill(rgb(0.3, 0.4, 0.5))
            .cache()
            .child(el().size(12.0, 12.0).fill(rgb(0.8, 0.8, 0.2)));
        let dot = el()
            .key("dot")
            .size(12.0, 12.0)
            .shrink_by(0.0)
            .fill(if s.tick % 2 == 0 { rgb(0.95, 0.25, 0.25) } else { rgb(0.25, 0.95, 0.45) });
        let list = col().key("list").w_full().growth(GrowthSpec::default()).virtual_rows(
            24,
            32.0,
            |_: &CachedListScene, i| format!("row-{i}").into(),
            |_: &CachedListScene, i| row().size(200.0, 32.0).shrink_by(0.0).fill(row_color(i)),
        );
        col()
            .w_full()
            .h_full()
            .fill(BG)
            .child(row().size(200.0, 20.0).shrink_by(0.0).gap(8.0).child(cached).child(dot))
            .child(col().key("vp").size(200.0, 120.0).shrink_by(0.0).scroll(ScrollSpec::default()).child(list))
    }

    let usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT
        | rune_gpu::TextureUsages::COPY_DST
        | rune_gpu::TextureUsages::COPY_SRC;
    let size = (200u32, 140u32);

    with_spatial_nodes_enabled(true, || {
        let Some(gpu) = Gpu::test_headless().filter(|g| !g.forces_whole_frames()) else { return };
        let mut renderer = new_renderer(&gpu);
        let mut damage = EmbedDamage::default();
        let tex = make_texture(&gpu.device, size, usage);
        let view = tex.create_view(&Default::default());
        let target = EmbedDamageTarget {
            size,
            format: OFFSCREEN_FORMAT,
            usage,
            swap: 1,
            has_compositor: false,
            has_alpha: false,
        };
        let mut rt = Runtime::new(
            CachedListScene { tick: 0 },
            cached_list_view,
            (size.0 as f32, size.1 as f32),
            Env::new(true, 1.0),
        );
        // Keep a persistent unarmed reference renderer so `El::cache` retains its layer texture
        // across steps identically to `renderer`.
        let mut ref_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        ref_renderer.attach_gpu(&gpu);
        let ref_tex = make_texture(&gpu.device, size, usage);
        let ref_view = ref_tex.create_view(&Default::default());

        rt.frame(DT);
        set_scroll_y(&mut rt, "vp", 48.0);
        for step in 0..3 {
            rt.update(|s, tx| { s.tick += 1; tx.instant(); });
            rt.frame(DT);
            assert!(rt.has_non_identity_spatial_nodes());
            assert!(rt.damage_hints().is_none(), "El::cache disables spatial damage hints");
            let (drawn, report) = draw_embed(&gpu, &mut renderer, &mut damage, &view, rt.core_mut(), target);
            assert_eq!(drawn, Err("not armed"), "step {step}");
            assert_eq!(report, EmbedDamageReport { damage_pct: 100, whole_why: Some("spatial") }, "step {step}");
            let mut ref_enc = gpu.device.create_command_encoder(&Default::default());
            let clear = rt.core().clear_color();
            host_step::draw_ui(&mut ref_renderer, &gpu, &mut ref_enc, &ref_view, rt.core_mut(), size, clear);
            ref_renderer.submit(&gpu.queue, ref_enc);
            assert_pixels_eq(
                &read_tex(&gpu, &tex, size),
                &read_tex(&gpu, &ref_tex, size),
                size.0,
                &format!("cached step {step}"),
            );
        }
    });
}
