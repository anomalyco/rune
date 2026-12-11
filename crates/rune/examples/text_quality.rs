//! Headless S5 raster oracle. Export the exact shaped glyph IDs/positions for CoreText.
use parley::PositionedLayoutItem;
use rune::color::hex;
use rune::render::{Gpu, Instance, NO_CLIP, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer, write_png};
use rune::text::{ATLAS_SIZE, TextSystem};
use rune::{Family, TextStyle};
use serde_json::json;
use std::path::Path;

// Experimental skrifa+zeno oracle, independent of the production atlas/cache. Used only when
// OUT FONT FAMILY HINT EMBOLDEN is supplied; HINT is auto/on/off, EMBOLDEN in device px.
#[allow(clippy::too_many_arguments)]
fn experimental(
    layout: &parley::Layout<rune::text::Ink>,
    scale: f32,
    origin: [f32; 2],
    hint: &str,
    embolden: f32,
    atlas: &mut rune::text::Atlas,
    cursor: &mut [u32; 3],
    out: &mut Vec<rune::text::GlyphQuad>,
) {
    use skrifa::MetadataProvider;
    use skrifa::instance::{LocationRef, NormalizedCoord, Size};
    use skrifa::outline::{DrawSettings, Engine, HintingInstance, HintingOptions, OutlinePen, SmoothMode, Target};
    use zeno::{Command, Format, Mask, Origin, Scratch, Stroke, Vector};
    struct Pen(Vec<Command>);
    impl OutlinePen for Pen {
        fn move_to(&mut self, x: f32, y: f32) { self.0.push(Command::MoveTo([x, y].into())); }
        fn line_to(&mut self, x: f32, y: f32) { self.0.push(Command::LineTo([x, y].into())); }
        fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) { self.0.push(Command::QuadTo([cx0, cy0].into(), [x, y].into())); }
        fn curve_to(&mut self, c0x: f32, c0y: f32, c1x: f32, c1y: f32, x: f32, y: f32) { self.0.push(Command::CurveTo([c0x, c0y].into(), [c1x, c1y].into(), [x, y].into())); }
        fn close(&mut self) { self.0.push(Command::Close); }
    }
    atlas.data.resize((ATLAS_SIZE * ATLAS_SIZE) as usize, 0);
    let mut scratch = Scratch::new();
    let do_hint = match hint {
        "on" => true,
        "off" => false,
        _ => scale < 1.5,
    };
    for line in layout.lines() {
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(gr) = item else {
                continue;
            };
            let run = gr.run();
            let font = run.font();
            let font = skrifa::FontRef::from_index(font.data.as_ref(), font.index).unwrap();
            let coords: Vec<NormalizedCoord> = run.normalized_coords().iter().map(|c| NormalizedCoord::from_bits(c.to_bits())).collect();
            let outlines = font.outline_glyphs();
            let hinter = do_hint.then(|| {
                let opts = HintingOptions {
                    engine: Engine::AutoFallback,
                    target: Target::Smooth { mode: SmoothMode::Lcd, symmetric_rendering: true, preserve_linear_metrics: true },
                };
                HintingInstance::new(&outlines, Size::new(run.font_size()), LocationRef::new(&coords), opts).ok()
            }).flatten();
            let mut rel = gr.offset();
            for g in gr.glyphs() {
                let x = ((origin[0] + rel + g.x) * 4.0).round() / 4.0;
                rel += g.advance;
                let Some(og) = outlines.get(skrifa::GlyphId::new(g.id)) else {
                    continue;
                };
                let mut pen = Pen(Vec::new());
                let settings = match &hinter {
                    Some(h) => DrawSettings::hinted(h, false),
                    None => DrawSettings::unhinted(Size::new(run.font_size()), LocationRef::new(&coords)),
                };
                if og.draw(settings, &mut pen).is_err() || pen.0.is_empty() {
                    continue;
                }
                let offset = Vector::new(x.fract() - embolden, -embolden);
                let mut data = Vec::new();
                let p = if embolden > 0.0 {
                    let (mut stroke_data, sp) = Mask::with_scratch(&pen.0[..], &mut scratch)
                        .format(Format::Alpha)
                        .origin(Origin::BottomLeft)
                        .style(Stroke::new(embolden * 2.0))
                        .offset(offset)
                        .render_offset(offset)
                        .inspect(|_, _, _| {})
                        .render();
                    let (fill_data, fp) = Mask::with_scratch(&pen.0[..], &mut scratch)
                        .format(Format::Alpha)
                        .origin(Origin::BottomLeft)
                        .offset(offset)
                        .render_offset(offset)
                        .inspect(|_, _, _| {})
                        .render();
                    let (dx, dy) = (fp.left - sp.left, sp.top - fp.top);
                    for r in 0..fp.height as i32 {
                        for c in 0..fp.width as i32 {
                            let (tx, ty) = (c + dx, r + dy);
                            if tx >= 0 && ty >= 0 && tx < sp.width as i32 && ty < sp.height as i32 {
                                let dst = &mut stroke_data[(ty * sp.width as i32 + tx) as usize];
                                *dst = (*dst).max(fill_data[(r * fp.width as i32 + c) as usize]);
                            }
                        }
                    }
                    data = stroke_data;
                    sp
                } else {
                    Mask::with_scratch(&pen.0[..], &mut scratch)
                        .format(Format::Alpha)
                        .origin(Origin::BottomLeft)
                        .offset(offset)
                        .render_offset(offset)
                        .inspect(|fmt, w, h| data.resize(fmt.buffer_size(w, h), 0))
                        .render_into(&mut data[..], None)
                };
                if p.width == 0 || p.height == 0 {
                    continue;
                }
                if cursor[0] + p.width + 1 >= ATLAS_SIZE {
                    cursor[0] = 1;
                    cursor[1] += cursor[2] + 1;
                    cursor[2] = 0;
                }
                assert!(
                    cursor[1] + p.height + 1 < ATLAS_SIZE,
                    "experimental atlas full"
                );
                for y in 0..p.height {
                    let dst = ((cursor[1] + y) * ATLAS_SIZE + cursor[0]) as usize;
                    atlas.data[dst..dst + p.width as usize].copy_from_slice(
                        &data[(y * p.width) as usize..((y + 1) * p.width) as usize],
                    );
                }
                out.push(rune::text::GlyphQuad {
                    rect: [
                        x.floor() + p.left as f32,
                        ((origin[1] + gr.baseline()).round() + g.y).round() - p.top as f32,
                        p.width as f32,
                        p.height as f32,
                    ],
                    uv: [cursor[0] as f32, cursor[1] as f32],
                    ink: 0,
                    byte: 0,
                    color: 0,
                    outline: None,
                    lcd: false,
                });
                cursor[0] += p.width + 1;
                cursor[2] = cursor[2].max(p.height);
            }
        }
    }
    atlas.dirty = Some((0, cursor[1] + cursor[2] + 1));
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let out = Path::new(args.get(1).expect("text_quality OUT [FONT FAMILY]"));
    std::fs::create_dir_all(out).unwrap();
    let path = args
        .get(2)
        .map(String::as_str)
        .unwrap_or("crates/rune/assets/Inter-Regular.ttf");
    let family = args.get(3).map(String::as_str).unwrap_or("Inter");
    let experiment = args
        .get(4)
        .map(|hint| (hint.as_str(), args.get(5).unwrap().parse::<f32>().unwrap()));
    let data: &'static [u8] = Box::leak(std::fs::read(path).unwrap().into_boxed_slice());
    let gpu = Gpu::new(Gpu::instance(), None);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    renderer.set_srgb_blend(false);
    let strings = [
        "Hamburgefontsiv 0123456789",
        "The quick brown fox jumps over the lazy dog.",
        "Settings / Model / Working / Copy",
        "Il1 O0 rn m ffi fi fl -> != <=",
        "lHEximnoAVWgjpq",
    ];
    for scale in [1.0f32, 2.0] {
        let (w, h) = ((800.0 * scale) as u32, (1100.0 * scale) as u32);
        let target = Offscreen::with_format(&gpu.device, w, h, OFFSCREEN_FORMAT_LINEAR);
        let mut text = TextSystem::new(&[data], (family, family));
        let mut quads = Vec::new();
        let mut rows = Vec::new();
        let mut cursor = [1, 1, 0];
        for (si, size) in [11.0, 12.0, 13.0, 15.0, 24.0].into_iter().enumerate() {
            for (ti, string) in strings.iter().enumerate() {
                let origin = [16.0 * scale, (8.0 + (si * 5 + ti) as f32 * 42.0) * scale];
                let mut style = TextStyle {
                    size,
                    weight: 400.0,
                    family: Family::Sans,
                    line_height: 0.0,
                    tracking: 0.0,
                    ..TextStyle::new(size, 400.0)
                };
                if rune::env::var("RUNE_TEXT_OPSZ").as_deref() == Some("point") { style = style.optical_size(size); }
                if rune::env::var("RUNE_TEXT_OPSZ").as_deref() == Some("legacy") { style = style.optical_sizing(rune::OpticalSize::FontDefault); }
                let layout = text.layout_rich(string, &[], style, scale, None);
                if let Some((hint, embolden)) = experiment {
                    experimental(
                        &layout,
                        scale,
                        origin,
                        hint,
                        embolden,
                        &mut text.atlas,
                        &mut cursor,
                        &mut quads,
                    );
                } else {
                    text.glyphs_for_layout(&layout, scale, origin, false, &mut quads);
                }
                let mut glyphs = Vec::new();
                for line in layout.lines() {
                    for item in line.items() {
                        let PositionedLayoutItem::GlyphRun(gr) = item else {
                            continue;
                        };
                        let mut rel = gr.offset();
                        for g in gr.glyphs() {
                            let x = ((origin[0] + rel + g.x) * 4.0).round() / 4.0;
                            let y = ((origin[1] + gr.baseline()).round() + g.y).round();
                            glyphs.push(json!({"id":g.id,"x":x,"y":y,"advance":g.advance}));
                            rel += g.advance;
                        }
                    }
                }
                rows.push(json!({"size":size,"text":string,"top":origin[1],"glyphs":glyphs,
                    "advance":layout.full_width(),"opsz":match style.optical_size {
                        rune::OpticalSize::Auto => Some(size), rune::OpticalSize::Fixed(value) => Some(value),
                        rune::OpticalSize::FontDefault => None,
                    }}));
            }
        }
        for dark in [false, true] {
            let (fg, bg) = if dark {
                (hex("#eeeeee").unwrap(), hex("#181818").unwrap())
            } else {
                (hex("#181818").unwrap(), hex("#eeeeee").unwrap())
            };
            let gamma = 1.0;
            let instances: Vec<_> = quads
                .iter()
                .map(|q| Instance {
                    rect: q.rect,
                    radii: [0.0; 4],
                    fill: fg.premul(1.0),
                    border: [0.0; 4],
                    params: [0.0, 2.0, q.atlas_page() as f32, gamma],
                    uv: [q.atlas_uv()[0], q.atlas_uv()[1], 0.0, 0.0],
                    clip: NO_CLIP,
                    fade: [0; 4],
                })
                .collect();
            renderer.prepare(&gpu.device, &gpu.queue, &mut text.atlas, &instances, (w, h));
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            renderer.draw(&mut encoder, &target.view, bg.premul(1.0));
            target.copy(&mut encoder);
            gpu.queue.submit([encoder.finish()]);
            let name = format!("{}-{}x", if dark { "dark" } else { "light" }, scale);
            write_png(
                &out.join(format!("rune-{name}.png")),
                w,
                h,
                &target.read(&gpu.device),
            )
            .unwrap();
            let file = std::fs::File::create(out.join(format!("{name}.json"))).unwrap();
            let mut writer = std::io::BufWriter::new(file);
            serde_json::to_writer_pretty(
                &mut writer,
                &json!({
                    "font": std::fs::canonicalize(path).unwrap(),
                    "family": family,
                    "scale": scale,
                    "width": w,
                    "height": h,
                    "fg": if dark { 238 } else { 24 },
                    "bg": if dark { 24 } else { 238 },
                    "gamma": gamma,
                    "rows": rows
                }),
            )
            .unwrap();
            std::io::Write::flush(&mut writer).unwrap();
        }
        // Raw coverage, independent of gamma/blending, for offline experiments.
        let mut raw = vec![0u8; (w * h * 4) as usize];
        for p in raw.as_chunks_mut::<4>().0 {
            p[3] = 255;
        }
        let pages: Vec<Vec<u8>> = (0..text.atlas.page_count())
            .map(|p| text.atlas.read_page_alpha(p))
            .collect();
        for q in &quads {
            let uv = q.atlas_uv();
            let data = &pages[q.atlas_page()];
            for y in 0..q.rect[3] as u32 {
                for x in 0..q.rect[2] as u32 {
                    let dx = q.rect[0] as u32 + x;
                    let dy = q.rect[1] as u32 + y;
                    if dx >= w || dy >= h {
                        continue;
                    }
                    let v = data
                        [((uv[1] as u32 + y) * ATLAS_SIZE + uv[0] as u32 + x) as usize];
                    let p = ((dy * w + dx) * 4) as usize;
                    for c in 0..3 {
                        raw[p + c] = v;
                    }
                }
            }
        }
        write_png(&out.join(format!("coverage-{scale}x.png")), w, h, &raw).unwrap();
        // 64 phases per device pixel across two pixels; each row is a frame.
        let (sw, sh) = (320, 128 * 40);
        let sweep = Offscreen::with_format(&gpu.device, sw, sh, OFFSCREEN_FORMAT_LINEAR);
        let style = TextStyle {
            size: 13.0,
            weight: 400.0,
            family: Family::Sans,
            line_height: 0.0,
            tracking: 0.0,
            ..TextStyle::new(13.0, 400.0)
        };
        let layout = text.layout_rich("lHEximno", &[], style, scale, None);
        let mut frames = Vec::with_capacity(128);
        let mut instances = Vec::new();
        for frame in 0..128 {
            let start = instances.len();
            let x = 16.0 + frame as f32 / 64.0;
            quads.clear();
            let origin = [x, frame as f32 * 40.0 + 2.0];
            if let Some((hint, embolden)) = experiment {
                experimental(
                    &layout,
                    scale,
                    origin,
                    hint,
                    embolden,
                    &mut text.atlas,
                    &mut cursor,
                    &mut quads,
                );
            } else {
                text.glyphs_for_layout(&layout, scale, origin, false, &mut quads);
            }
            for q in &quads {
                instances.push(Instance {
                    rect: q.rect,
                    radii: [0.0; 4],
                    fill: [1.0; 4],
                    border: [0.0; 4],
                    params: [0.0, 2.0, q.atlas_page() as f32, 1.0],
                    uv: [q.atlas_uv()[0], q.atlas_uv()[1], 0.0, 0.0],
                    clip: NO_CLIP,
                    fade: [0; 4],
                });
            }
            frames.push(json!({"x":x,"instances":instances.len()-start}));
        }
        renderer.prepare(
            &gpu.device,
            &gpu.queue,
            &mut text.atlas,
            &instances,
            (sw, sh),
        );
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &sweep.view, [0.0, 0.0, 0.0, 1.0]);
        sweep.copy(&mut encoder);
        gpu.queue.submit([encoder.finish()]);
        write_png(
            &out.join(format!("phases-{scale}x.png")),
            sw,
            sh,
            &sweep.read(&gpu.device),
        )
        .unwrap();
        let file = std::fs::File::create(out.join(format!("phases-{scale}x.json"))).unwrap();
        let mut writer = std::io::BufWriter::new(file);
        serde_json::to_writer(&mut writer, &frames).unwrap();
        std::io::Write::flush(&mut writer).unwrap();
    }
}
