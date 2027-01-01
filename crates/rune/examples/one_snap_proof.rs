//! Headless proof generator for the concentric placement scenes: two primitives in the same box
//! keep the same centre and drawn size whether still, scaled, anchored, gliding on a spring, or
//! swapping between `canvas` and `icon`.
//!
//! Writes the frames and the table a before/after proof clip needs, without touching a display:
//!
//!   RUNE_ONE_SNAP_DUMP=<dir> cargo run -p rune --example one_snap_proof
//!
//! <dir> gets `frame_000.png`..`frame_209.png` (the three-act sequence) and `metrics.json` (the
//! centre-offset table: still, moving and swap, as p50/p95/max in device px, and the drawn areas
//! on either side of the swap).
//!
//! The four assertions on these scenes live in `src/runtime/tests/one_snap.rs`; this tool only
//! draws and measures them, so it prints a summary and writes the files rather than asserting.
use rune::render::{Gpu, Offscreen, Renderer, write_png};
use rune::{Align, Color, Cx, El, Env, Icon, Runtime, Shape, Side, Spring, canvas, col, el, icon, row};

const FORMAT: rune_gpu::TextureFormat = rune_gpu::TextureFormat::Rgba8Unorm;
const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

static RING_ICON: Icon = Icon {
    name: "ring",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="6.5" stroke="currentColor" stroke-width="1.5" fill="none"/>"#,
};

static DISC_ICON: Icon = Icon {
    name: "disc",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="4" fill="currentColor"/>"#,
};

/// Symmetric 64-gon around `(cx, cy)`: 4-fold symmetric so its exact centroid is `(cx, cy)`.
fn circle_pts(cx: f32, cy: f32, r: f32) -> Vec<[f32; 2]> {
    (0..64)
        .map(|k| {
            let (sin, cos) = (std::f32::consts::TAU * k as f32 / 64.0).sin_cos();
            [cx + r * cos, cy + r * sin]
        })
        .collect()
}

fn disc_shape(r: f32, color: Color) -> Shape {
    Shape::new().fill(circle_pts(8.0, 8.0, r), color)
}

struct Bench {
    gpu: Gpu,
    renderer: Renderer,
    target: Offscreen,
    dw: u32,
    dh: u32,
}

impl Bench {
    fn new(w: u32, h: u32, scale: f32) -> Option<Self> {
        let gpu = Gpu::test_headless()?;
        let renderer = Renderer::new(&gpu.device, FORMAT);
        let (dw, dh) = ((w as f32 * scale) as u32, (h as f32 * scale) as u32);
        let target = Offscreen::with_format(&gpu.device, dw, dh, FORMAT);
        Some(Self { gpu, renderer, target, dw, dh })
    }

    fn draw<S: 'static>(&mut self, rt: &mut Runtime<S>, clear: [f64; 4]) -> Vec<u8> {
        self.renderer.upload_images(&self.gpu.device, &self.gpu.queue, &mut rt.images);
        self.renderer.prepare(
            &self.gpu.device,
            &self.gpu.queue,
            &mut rt.text.atlas,
            &rt.instances,
            (self.dw, self.dh),
        );
        let mut enc = self.gpu.device.create_command_encoder(&Default::default());
        self.renderer.draw(
            &mut enc,
            &self.target.view,
            clear.map(|v| v as f32),
        );
        self.target.copy(&mut enc);
        self.renderer.submit(&self.gpu.queue, enc);
        self.target.read(&self.gpu.device)
    }
}

/// Coverage-weighted `[cx, cy]` (device px) and total pixel area (`sum(cov / 255)`) of channel `ch`
/// inside `rgba` (`dw × dh`).
fn channel_moments(rgba: &[u8], dw: u32, dh: u32, ch: usize) -> ([f32; 2], f32) {
    let (mut sum, mut sx, mut sy) = (0.0f64, 0.0f64, 0.0f64);
    for y in 0..dh {
        for x in 0..dw {
            let v = rgba[((y * dw + x) * 4) as usize + ch] as f64 / 255.0;
            if v > 0.0 {
                sum += v;
                sx += v * (x as f64 + 0.5);
                sy += v * (y as f64 + 0.5);
            }
        }
    }
    assert!(sum > 0.0, "channel {ch} must have non-zero coverage");
    ([(sx / sum) as f32, (sy / sum) as f32], sum as f32)
}

fn percentile_sorted(xs: &[f32], p: f32) -> f32 {
    if xs.is_empty() {
        return 0.0;
    }
    let idx = ((xs.len() - 1) as f32 * p).round() as usize;
    xs[idx]
}

#[derive(Clone, Copy)]
struct ScaledCase {
    at: [f32; 2],
    zoom: f32,
    anchored: bool,
    only_icon_disc: bool,
}

fn scaled_view(s: &ScaledCase, _: &mut Cx<ScaledCase>) -> El {
    let badge = if s.only_icon_disc {
        el().key("badge")
            .size(16.0, 16.0)
            .child(icon(&DISC_ICON, 16.0).color(RED).absolute(0.0, 0.0))
    } else {
        el().key("badge")
            .size(16.0, 16.0)
            .fill(BLUE)
            .child(icon(&RING_ICON, 16.0).color(RED).absolute(0.0, 0.0))
            .child(canvas(disc_shape(4.0, GREEN)).size(16.0, 16.0).absolute(0.0, 0.0))
    };
    if s.anchored {
        let page = col()
            .key("page")
            .size(120.0, 120.0)
            .scale(s.zoom)
            .origin(0.0, 0.0)
            .child(el().key("anchor").absolute(12.0 + s.at[0], 10.0 + s.at[1]).size(24.0, 8.0));
        let pop = col()
            .key("pop")
            .padding(6.0)
            .fill(Color { r: 0.0, g: 0.0, b: 0.25, a: 1.0 })
            .child(badge)
            .anchored("anchor", Side::Bottom, Align::Start, 4.0);
        col().size(160.0, 160.0).children([page, pop])
    } else {
        col().size(160.0, 160.0).child(
            col()
                .key("scaled")
                .size(100.0, 100.0)
                .scale(s.zoom)
                .origin(0.0, 0.0)
                .child(badge.absolute(14.0 + s.at[0], 14.0 + s.at[1])),
        )
    }
}

#[derive(Clone, Copy)]
struct MovingCase {
    at: [f32; 2],
    zoom: f32,
}

fn moving_view(s: &MovingCase, _: &mut Cx<MovingCase>) -> El {
    let badge = el()
        .key("badge")
        .size(16.0, 16.0)
        .fill(BLUE)
        .offset(s.at[0], s.at[1])
        .offset_motion(Spring::new(0.45, 0.0))
        .child(icon(&RING_ICON, 16.0).color(RED).absolute(0.0, 0.0))
        .child(canvas(disc_shape(4.0, GREEN)).size(16.0, 16.0).absolute(0.0, 0.0));
    col().size(120.0, 120.0).child(
        col()
            .key("stage")
            .size(96.0, 96.0)
            .scale(s.zoom)
            .origin(0.0, 0.0)
            .child(badge.absolute(14.15, 16.35)),
    )
}

#[derive(Clone, Copy)]
struct SwapCase {
    swapped: bool,
    disc_r: f32,
}

fn swap_view(s: &SwapCase, _: &mut Cx<SwapCase>) -> El {
    let page = col()
        .key("page")
        .size(120.0, 120.0)
        .scale(1.6)
        .origin(0.0, 0.0)
        .child(el().key("anchor").absolute(12.2, 10.35).size(24.0, 8.0));
    let indicator = if s.swapped {
        el().key("badge")
            .size(16.0, 16.0)
            .child(icon(&RING_ICON, 16.0).color(BLUE).absolute(0.0, 0.0))
            .child(icon(&DISC_ICON, 16.0).color(RED).absolute(0.0, 0.0))
    } else {
        el().key("badge")
            .size(16.0, 16.0)
            .child(icon(&RING_ICON, 16.0).color(BLUE).absolute(0.0, 0.0))
            .child(canvas(disc_shape(s.disc_r, RED)).size(16.0, 16.0).absolute(0.0, 0.0))
    };
    let pop = col()
        .key("pop")
        .padding(6.15)
        .child(indicator)
        .anchored("anchor", Side::Bottom, Align::Start, 4.1);
    col().size(160.0, 160.0).children([page, pop])
}

#[derive(Clone, Copy)]
struct ProofScene {
    at: [f32; 2],
    zoom: f32,
    disc_r: f32,
    swapped: bool,
}

fn proof_view(s: &ProofScene, _: &mut Cx<ProofScene>) -> El {
    let accent = Color { r: 0.96, g: 0.28, b: 0.24, a: 1.0 };
    let ring_col = Color { r: 0.92, g: 0.94, b: 0.98, a: 1.0 };
    let card_bg = Color { r: 0.08, g: 0.09, b: 0.12, a: 1.0 };
    let card_border = Color { r: 0.20, g: 0.23, b: 0.30, a: 1.0 };

    let indicator = if s.swapped {
        el().key("badge")
            .size(16.0, 16.0)
            .child(icon(&RING_ICON, 16.0).color(ring_col).absolute(0.0, 0.0))
            .child(icon(&DISC_ICON, 16.0).color(accent).absolute(0.0, 0.0))
    } else {
        el().key("badge")
            .size(16.0, 16.0)
            .child(icon(&RING_ICON, 16.0).color(ring_col).absolute(0.0, 0.0))
            .child(canvas(disc_shape(s.disc_r, accent)).size(16.0, 16.0).absolute(0.0, 0.0))
    };

    let page = col()
        .key("page")
        .size(90.0, 90.0)
        .scale(s.zoom)
        .scale_motion(Spring::new(0.42, 0.0))
        .origin(0.0, 0.0)
        .child(
            el().key("anchor")
                .absolute(7.2, 4.35)
                .offset(s.at[0], s.at[1])
                .offset_motion(Spring::new(0.55, 0.0))
                .size(20.0, 4.0),
        );

    let pop = row()
        .key("pop")
        .padding(7.15)
        .gap(6.0)
        .radius(8.0)
        .fill(card_bg)
        .border(1.0, card_border)
        .child(indicator)
        .anchored("anchor", Side::Bottom, Align::Start, 3.1);

    col().size(80.0, 80.0).children([page, pop])
}

fn main() {
    let Some(dir) = std::env::var_os("RUNE_ONE_SNAP_DUMP") else {
        eprintln!("one_snap_proof: set RUNE_ONE_SNAP_DUMP=<dir> to write frames and metrics.json");
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();

    let Some(mut bench160) = Bench::new(160, 160, 2.0) else { return };
    let mut still_scaled_errs = Vec::with_capacity(25);
    let mut still_anchored_errs = Vec::with_capacity(25);
    let mut disc_icon_area = 0.0f32;
    let mut disc_shape_area = 0.0f32;

    for anchored in [false, true] {
        for iy in 0..5 {
            for ix in 0..5 {
                let at = [ix as f32 * 0.21, iy as f32 * 0.21];
                let mut rt = Runtime::new(
                    ScaledCase { at, zoom: 1.6, anchored, only_icon_disc: false },
                    scaled_view,
                    (160.0, 160.0),
                    Env::new(true, 2.0),
                );
                rt.frame(0.0);
                rt.frame(1.0 / 120.0);
                let rgba = bench160.draw(&mut rt, [0.0; 4]);
                let (ci, _) = channel_moments(&rgba, bench160.dw, bench160.dh, 0);
                let (cs, s_area) = channel_moments(&rgba, bench160.dw, bench160.dh, 1);
                let (dx, dy) = (ci[0] - cs[0], ci[1] - cs[1]);
                let dist = (dx * dx + dy * dy).sqrt();
                if anchored {
                    still_anchored_errs.push(dist);
                } else {
                    still_scaled_errs.push(dist);
                }
                if anchored && ix == 1 && iy == 2 {
                    disc_shape_area = s_area;
                    let mut rt_disc = Runtime::new(
                        ScaledCase { at, zoom: 1.6, anchored: true, only_icon_disc: true },
                        scaled_view,
                        (160.0, 160.0),
                        Env::new(true, 2.0),
                    );
                    rt_disc.frame(0.0);
                    rt_disc.frame(1.0 / 120.0);
                    let rgba_d = bench160.draw(&mut rt_disc, [0.0; 4]);
                    disc_icon_area = channel_moments(&rgba_d, bench160.dw, bench160.dh, 0).1;
                }
            }
        }
    }

    let Some(mut bench120) = Bench::new(120, 120, 2.0) else { return };
    let mut moving_errs = Vec::with_capacity(90);
    let mut rt_move = Runtime::new(
        MovingCase { at: [0.0, 0.0], zoom: 1.6 },
        moving_view,
        (120.0, 120.0),
        Env::new(true, 2.0),
    );
    rt_move.frame(0.0);
    rt_move.frame(1.0 / 120.0);
    rt_move.update(|s, _| s.at = [17.35, 13.65]);
    for _ in 0..90 {
        rt_move.frame(1.0 / 120.0);
        let rgba = bench120.draw(&mut rt_move, [0.0; 4]);
        let (ci, _) = channel_moments(&rgba, bench120.dw, bench120.dh, 0);
        let (cs, _) = channel_moments(&rgba, bench120.dw, bench120.dh, 1);
        let (dx, dy) = (ci[0] - cs[0], ci[1] - cs[1]);
        moving_errs.push((dx * dx + dy * dy).sqrt());
    }

    let mut rt_swap = Runtime::new(
        SwapCase { swapped: false, disc_r: 2.8 },
        swap_view,
        (160.0, 160.0),
        Env::new(true, 2.0),
    );
    rt_swap.frame(0.0);
    let mut swap_centres = Vec::with_capacity(60);
    let mut swap_areas = Vec::with_capacity(60);
    for f in 0..60 {
        let u = (f as f32 / 30.0).clamp(0.0, 1.0);
        let inv = 1.0 - u;
        let r = 2.8 + (4.0 - 2.8) * (1.0 - inv * inv * inv);
        let swapped = f >= 36;
        rt_swap.update(|s, _| {
            s.disc_r = r;
            s.swapped = swapped;
        });
        rt_swap.frame(1.0 / 120.0);
        let rgba = bench160.draw(&mut rt_swap, [0.0; 4]);
        let (c, a) = channel_moments(&rgba, bench160.dw, bench160.dh, 0);
        swap_centres.push(c);
        swap_areas.push(a);
    }
    let mut swap_step_errs: Vec<f32> = swap_centres
        .windows(2)
        .map(|w| {
            let (dx, dy) = (w[1][0] - w[0][0], w[1][1] - w[0][1]);
            (dx * dx + dy * dy).sqrt()
        })
        .collect();
    let swap_jump = swap_step_errs[35];

    // Render 210 tightly-cropped 160×160 px frames of the 3-act visual sequence:
    //   0..70:  zoom 1.0 -> 1.6 while inner canvas disc pulses inside outer icon ring
    //   70..130: held at 1.6x fractional offset; frame 100 swaps canvas disc -> icon disc
    //   130..210: diagonal spring glide across subpixel offsets and settle
    let Some(mut bench_clip) = Bench::new(80, 80, 2.0) else { return };
    let mut rt_clip = Runtime::new(
        ProofScene { at: [0.0, 0.0], zoom: 1.0, disc_r: 2.6, swapped: false },
        proof_view,
        (80.0, 80.0),
        Env::new(true, 2.0),
    );
    rt_clip.frame(0.0);
    for f in 0..210 {
        rt_clip.update(|s, _| {
            s.zoom = if f >= 4 { 1.6 } else { 1.0 };
            let u = ((f as f32 - 4.0) / 56.0).clamp(0.0, 1.0);
            let inv = 1.0 - u;
            s.disc_r = 2.6 + (4.0 - 2.6) * (1.0 - inv * inv * inv);
            s.swapped = (100..150).contains(&f) || f >= 185;
            if f == 130 {
                s.at = [7.35, 6.65];
            }
        });
        rt_clip.frame(1.0 / 120.0);
        let rgba = bench_clip.draw(&mut rt_clip, [0.03, 0.035, 0.045, 1.0]);
        write_png(&dir.join(format!("frame_{f:03}.png")), bench_clip.dw, bench_clip.dh, &rgba).unwrap();
    }

    still_scaled_errs.sort_unstable_by(f32::total_cmp);
    still_anchored_errs.sort_unstable_by(f32::total_cmp);
    moving_errs.sort_unstable_by(f32::total_cmp);
    swap_step_errs.sort_unstable_by(f32::total_cmp);
    let report = rune_json::json!({
        "still_scaled": {
            "max_px": percentile_sorted(&still_scaled_errs, 1.0),
            "p95_px": percentile_sorted(&still_scaled_errs, 0.95),
            "median_px": percentile_sorted(&still_scaled_errs, 0.50),
        },
        "still_anchored": {
            "max_px": percentile_sorted(&still_anchored_errs, 1.0),
            "p95_px": percentile_sorted(&still_anchored_errs, 0.95),
            "median_px": percentile_sorted(&still_anchored_errs, 0.50),
        },
        "moving": {
            "max_px": percentile_sorted(&moving_errs, 1.0),
            "p95_px": percentile_sorted(&moving_errs, 0.95),
            "median_px": percentile_sorted(&moving_errs, 0.50),
        },
        "swap": {
            "boundary_jump_px": swap_jump,
            "max_step_px": percentile_sorted(&swap_step_errs, 1.0),
            "p95_step_px": percentile_sorted(&swap_step_errs, 0.95),
            "shape_area_px": swap_areas[35],
            "icon_area_px": swap_areas[36],
            "disc_shape_area_px": disc_shape_area,
            "disc_icon_area_px": disc_icon_area,
        }
    });
    let file = std::fs::File::create(dir.join("metrics.json")).unwrap();
    let mut w = std::io::BufWriter::new(file);
    let bytes = rune_json::to_vec_pretty(&report).unwrap();
    std::io::Write::write_all(&mut w, &bytes).unwrap();
    std::io::Write::flush(&mut w).unwrap();
    println!("one_snap_proof: 210 frames and metrics.json in {}", dir.display());
}
