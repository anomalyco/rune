//! Unit tests for CPU-capable [`Compositor`], [`EffectCompositor`], [`EffectPainter`],
//! [`EffectRegistry`], [`CpuFrame`], and `HeadlessCpu` routing under `CpuFirst::Only`.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use super::*;
use crate::render::cpu_boot::{CpuPainter, NeedsGpu, Scene, Target};
use crate::{App, AppSpec, Color, CpuFirst, Cx, Env, Runtime, effect, el};

const MARK_BG: u32 = 101;
const MARK_GPU_ONLY: u32 = 202;

fn srgb(r: u8, g: u8, b: u8, a: u8) -> Color {
    Color {
        r: rune_motion::srgb_decode(f32::from(r) / 255.0),
        g: rune_motion::srgb_decode(f32::from(g) / 255.0),
        b: rune_motion::srgb_decode(f32::from(b) / 255.0),
        a: f32::from(a) / 255.0,
    }
}

struct GpuOnlyCompositor;

impl Compositor<()> for GpuOnlyCompositor {
    fn render(&mut self, f: &mut Frame<'_, ()>) {
        f.draw_ui();
    }
}

struct GpuOnlyPainter;

impl EffectPainter for GpuOnlyPainter {
    fn draw(&mut self, _pass: &mut rune_gpu::RenderPass<'_>, _site: &crate::render::EffectSite<'_>) {}
}

struct CpuInvertPainter {
    prepares: Arc<AtomicUsize>,
    draws: Arc<AtomicUsize>,
}

impl EffectPainter for CpuInvertPainter {
    fn draw(&mut self, _pass: &mut rune_gpu::RenderPass<'_>, _site: &crate::render::EffectSite<'_>) {}

    fn supports_cpu(&self) -> bool {
        true
    }

    fn prepare_cpu(&mut self, _f: &mut CpuPaintFrame<'_>) {
        self.prepares.fetch_add(1, Ordering::SeqCst);
    }

    fn draw_cpu(&mut self, site: &mut CpuEffectSite<'_>) {
        self.draws.fetch_add(1, Ordering::SeqCst);
        let bd = site.backdrop.expect("effect_backdrop(true) snapshot");
        let [sx, sy, sw, sh] = site.scissor;
        for y in sy..sy + sh {
            for x in sx..sx + sw {
                if let Some([b, g, r, a]) = bd.get_bgra(x, y) {
                    site.target.write_bgra(x, y, [255 - b, 255 - g, 255 - r, a]);
                }
            }
        }
    }
}

struct CpuTintCompositor {
    calls: Arc<AtomicUsize>,
    unchanged: bool,
}

impl Compositor<()> for CpuTintCompositor {
    fn render(&mut self, f: &mut Frame<'_, ()>) {
        f.draw_ui();
    }

    fn supports_cpu(&self) -> bool {
        true
    }

    fn render_cpu(&mut self, f: &mut CpuFrame<'_, ()>) {
        if self.unchanged {
            f.effects_unchanged();
        }
        let calls = Arc::clone(&self.calls);
        f.draw_ui_with(&mut |site| {
            calls.fetch_add(1, Ordering::SeqCst);
            let bd = site.backdrop.expect("backdrop");
            let [sx, sy, sw, sh] = site.scissor;
            for y in sy..sy + sh {
                for x in sx..sx + sw {
                    let [b, g, r, a] = bd.get_bgra(x, y).expect("in scissor");
                    // Swap R and B channels so CPU hook output is unambiguously verifiable.
                    site.target.write_bgra(x, y, [r, g, b, a]);
                }
            }
        })
        .ok();
    }
}

#[test]
fn default_compositor_and_gpu_only_painter_keep_supports_cpu_false_and_needs_gpu_effect() {
    let gpu_only = GpuOnlyCompositor;
    assert!(!gpu_only.supports_cpu());

    let mut reg = EffectRegistry::new();
    // Empty registry supports CPU default UI pass.
    assert!(reg.supports_cpu());
    // Adding a GPU-only painter flips `supports_cpu()` to `false`.
    reg.register(MARK_GPU_ONLY, GpuOnlyPainter);
    assert!(!reg.supports_cpu());
    let stateless = StatelessCompositor::new(reg);
    assert!(!<StatelessCompositor<EffectRegistry> as Compositor<()>>::supports_cpu(&stateless));

    // A scene with `compositor(true)` and an `El::effect` slot continues reporting `NeedsGpu::Effect`
    // under plain `CpuPainter::paint`.
    let mut rt = Runtime::new(
        (),
        |_, _| effect(MARK_GPU_ONLY).size(32.0, 32.0).effect_backdrop(true),
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (64, 64), [0.0; 4])
        .compositor(true)
        .effect_backdrops(rt.core().effect_backdrops()).spatial_nodes(rt.spatial_nodes());
    assert_eq!(scene.needs_gpu(), Some(NeedsGpu::Effect));
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; 64 * 64 * 4];
    assert_eq!(
        painter.paint(&scene, &mut Target::new(&mut buf, 64, 64)).unwrap_err(),
        NeedsGpu::Effect,
    );
}

#[test]
fn cpu_compositor_and_effect_registry_render_exact_pixels_via_cpu_frame() {
    let mut rt = Runtime::new(
        (),
        |_, _| {
            el().w_full()
                .h_full()
                .fill(srgb(200, 60, 40, 255))
                .child(
                    effect(MARK_BG)
                        .absolute(8.0, 8.0)
                        .size(32.0, 32.0)
                        .effect_backdrop(true)
                        .effect_backdrop_bounded(true),
                )
        },
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. Direct `Compositor::render_cpu` via `frame::compositor::render_cpu`.
    let calls = Arc::new(AtomicUsize::new(0));
    let mut comp = CpuTintCompositor {
        calls: Arc::clone(&calls),
        unchanged: true,
    };
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; 64 * 64 * 4];
    let out1 = crate::frame::compositor::render_cpu(
        Some(&mut comp),
        &mut rt,
        crate::frame::compositor::CpuCompositorArgs {
            painter: &mut painter,
            pixels: &mut buf,
            size: (64, 64),
            stride: 64 * 4,
            lcd: false,
            degraded: false,
            dt: 0.0,
            update_ms: 0.0,
        },
    );
    assert!(out1.painted.is_ok());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    // Outside slot: BGRA = [40, 60, 200, 255]. Inside slot (R/B swapped): BGRA = [200, 60, 40, 255].
    let out_px = &buf[(2 * 64 + 2) * 4..(2 * 64 + 2) * 4 + 4];
    let in_px = &buf[(16 * 64 + 16) * 4..(16 * 64 + 16) * 4 + 4];
    assert_eq!(out_px, &[40, 60, 200, 255]);
    assert_eq!(in_px, &[200, 60, 40, 255]);

    // Second identical frame with `f.effects_unchanged()` hits 0-tile fast path!
    let out2 = crate::frame::compositor::render_cpu(
        Some(&mut comp),
        &mut rt,
        crate::frame::compositor::CpuCompositorArgs {
            painter: &mut painter,
            pixels: &mut buf,
            size: (64, 64),
            stride: 64 * 4,
            lcd: false,
            degraded: false,
            dt: 0.016,
            update_ms: 0.0,
        },
    );
    assert_eq!(out2.painted.expect("idle painted").dirty_tiles, 0);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // 2. `EffectRegistry` wrapped in `StatelessCompositor` with all CPU-capable painters.
    let prepares = Arc::new(AtomicUsize::new(0));
    let draws = Arc::new(AtomicUsize::new(0));
    let mut reg = EffectRegistry::new();
    reg.register(
        MARK_BG,
        CpuInvertPainter {
            prepares: Arc::clone(&prepares),
            draws: Arc::clone(&draws),
        },
    );
    assert!(reg.supports_cpu());
    let mut stateless = StatelessCompositor::new(reg);
    assert!(<StatelessCompositor<EffectRegistry> as Compositor<()>>::supports_cpu(&stateless));

    let mut reg_painter = CpuPainter::new(1);
    let mut reg_buf = vec![0u8; 64 * 64 * 4];
    let reg_out = crate::frame::compositor::render_cpu(
        Some(&mut stateless),
        &mut rt,
        crate::frame::compositor::CpuCompositorArgs {
            painter: &mut reg_painter,
            pixels: &mut reg_buf,
            size: (64, 64),
            stride: 64 * 4,
            lcd: false,
            degraded: false,
            dt: 0.0,
            update_ms: 0.0,
        },
    );
    assert!(reg_out.painted.is_ok());
    assert_eq!(prepares.load(Ordering::SeqCst), 1);
    assert_eq!(draws.load(Ordering::SeqCst), 1);
    let inv_px = &reg_buf[(16 * 64 + 16) * 4..(16 * 64 + 16) * 4 + 4];
    assert_eq!(inv_px, &[215, 195, 55, 255]);
}

#[test]
fn headless_cpu_only_runs_cpu_capable_effect_registry_without_gpu() {
    let _turn = crate::tooling::headless_run::test_turn();
    let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
    let cap_sink = Arc::clone(&captured);
    let prepares = Arc::new(AtomicUsize::new(0));
    let draws = Arc::new(AtomicUsize::new(0));

    let mut reg = EffectRegistry::new();
    reg.register(
        MARK_BG,
        CpuInvertPainter {
            prepares: Arc::clone(&prepares),
            draws: Arc::clone(&draws),
        },
    );

    let spec = AppSpec::new(
        "cpu-effect-registry",
        (48.0, 32.0),
        || (),
        |_: &(), _: &mut Cx<()>| {
            el().w_full()
                .h_full()
                .fill(srgb(200, 60, 40, 255))
                .child(
                    effect(MARK_BG)
                        .absolute(8.0, 8.0)
                        .size(24.0, 16.0)
                        .effect_backdrop(true)
                        .effect_backdrop_bounded(true),
                )
        },
    );

    App::new(spec)
        .cpu_first(CpuFirst::Only)
        .effect_compositor(reg)
        .on_captured_frame(move |frame| {
            assert_eq!((frame.width, frame.height), (48, 32));
            *cap_sink.lock().unwrap() = frame.rgba;
            Ok(())
        })
        .args(["--frames", "1", "--fps", "60", "--scale", "1"].map(String::from))
        .try_run()
        .expect("HeadlessCpu under CpuFirst::Only must render CPU-capable EffectRegistry");

    assert!(prepares.load(Ordering::SeqCst) >= 1);
    assert!(draws.load(Ordering::SeqCst) >= 1);

    let rgba = captured.lock().unwrap();
    assert_eq!(rgba.len(), 48 * 32 * 4);
    // Outside slot at (2, 2): straight RGBA = [200, 60, 40, 255].
    let out_i = (2 * 48 + 2) * 4;
    assert_eq!(&rgba[out_i..out_i + 4], &[200, 60, 40, 255]);
    // Inside slot at (16, 16): inverted RGB -> straight RGBA = [55, 195, 215, 255].
    let in_i = (16 * 48 + 16) * 4;
    assert_eq!(&rgba[in_i..in_i + 4], &[55, 195, 215, 255]);
}

#[test]
fn target_mut_invalidates_retained_hashes_and_reports_full_damage() {
    struct DirectOverlayCompositor {
        draw_overlay: bool,
    }

    impl Compositor<()> for DirectOverlayCompositor {
        fn render(&mut self, f: &mut Frame<'_, ()>) {
            f.draw_ui();
        }

        fn supports_cpu(&self) -> bool {
            true
        }

        fn render_cpu(&mut self, f: &mut CpuFrame<'_, ()>) {
            f.draw_ui().ok();
            if self.draw_overlay {
                let mut tgt = f.target_mut();
                assert!(tgt.write_bgra(10, 10, [0, 255, 0, 255]));
            }
        }
    }

    let mut rt = Runtime::new(
        (),
        |_, _| el().w_full().h_full().fill(srgb(200, 60, 40, 255)),
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let mut comp = DirectOverlayCompositor { draw_overlay: false };
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; 64 * 64 * 4];

    // Frame 1: plain UI fills retained buffer with [40, 60, 200, 255].
    let out1 = crate::frame::compositor::render_cpu(
        Some(&mut comp),
        &mut rt,
        crate::frame::compositor::CpuCompositorArgs {
            painter: &mut painter,
            pixels: &mut buf,
            size: (64, 64),
            stride: 64 * 4,
            lcd: false,
            degraded: false,
            dt: 0.0,
            update_ms: 0.0,
        },
    );
    assert!(out1.painted.is_ok());

    // Frame 2: UI is unchanged (0-tile idle inside `draw_ui()`), then `target_mut()` writes green
    // at (10, 10). Returned damage must NOT be empty; it must widen to full frame and forget hashes.
    comp.draw_overlay = true;
    let out2 = crate::frame::compositor::render_cpu(
        Some(&mut comp),
        &mut rt,
        crate::frame::compositor::CpuCompositorArgs {
            painter: &mut painter,
            pixels: &mut buf,
            size: (64, 64),
            stride: 64 * 4,
            lcd: false,
            degraded: false,
            dt: 0.016,
            update_ms: 0.0,
        },
    );
    let p2 = out2.painted.expect("frame 2 painted");
    assert_eq!(p2.rects, vec![[0, 0, 64, 64]], "target_mut() must widen damage to full frame");
    assert!(p2.dirty_tiles > 0);
    assert!(p2.scrolled.is_none());
    let at = (10 * 64 + 10) * 4;
    assert_eq!(&buf[at..at + 4], &[0, 255, 0, 255]);

    // Frame 3: overlay turns off while UI instances stay identical. Because frame 2 called
    // `painter.forget()`, frame 3 repaints over the stale green pixel instead of hitting 0-tile idle!
    comp.draw_overlay = false;
    let out3 = crate::frame::compositor::render_cpu(
        Some(&mut comp),
        &mut rt,
        crate::frame::compositor::CpuCompositorArgs {
            painter: &mut painter,
            pixels: &mut buf,
            size: (64, 64),
            stride: 64 * 4,
            lcd: false,
            degraded: false,
            dt: 0.016,
            update_ms: 0.0,
        },
    );
    let p3 = out3.painted.expect("frame 3 painted");
    assert!(p3.dirty_tiles > 0, "post-target_mut() frame must repaint invalidated tiles");
    assert_eq!(&buf[at..at + 4], &[40, 60, 200, 255]);
}