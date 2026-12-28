//! Built-in golden-master (GM) conformance scenes covering every [`crate::CanvasOp`] variant.

use std::sync::Arc;

use rune_core::{BlendMode, Color, ColorMatrix};
use rune_paint::{
    BlurStyle, ColorFilter, GradientInterpolation, GradientKind, GradientStop, LocalMatrix,
    PaintShader, RenderEffect, RenderEffectChain, ShaderSampling, TileMode,
};
use rune_shape::{ClipOp, FillRule, LineCap, LineJoin, Path};
use rune_text::{ExternalGlyph, FontBlob};

use crate::conformance::{GmScene, Tolerance};
use crate::matrix::{Matrix, RRect};
use crate::paint::{
    GlyphRun, ImageData, ImageLattice, ImageSampling, LatticeRectType, Paint, PaintStyle,
    PathEffect, PointMode, SaveLayerRec, ShadowRec, TextBlob, VertexMode, Vertices,
};
use crate::record::{Picture, Recorder};

const PLEX_MONO: &[u8] = include_bytes!("../../rune-text-fonts/assets/IBMPlexMono-Regular.ttf");

/// Returns the full built-in GM suite covering all 33 [`crate::ALL_OP_KINDS`] commands.
pub fn builtin_gms() -> Vec<GmScene> {
    vec![
        GmScene {
            name: "save_restore_transforms",
            width: 192,
            height: 128,
            tolerance: Tolerance::new(2, 0.01).with_max_mean_error(0.5),
            build: gm_save_restore_transforms,
        },
        GmScene {
            name: "shapes_basic",
            width: 192,
            height: 128,
            tolerance: Tolerance::new(2, 0.01).with_max_mean_error(0.5),
            build: gm_shapes_basic,
        },
        GmScene {
            name: "paths_fill_rules",
            width: 192,
            height: 128,
            tolerance: Tolerance::new(2, 0.015).with_max_mean_error(0.6),
            build: gm_paths_fill_rules,
        },
        GmScene {
            name: "paths_strokes",
            width: 192,
            height: 128,
            tolerance: Tolerance::new(2, 0.015).with_max_mean_error(0.6),
            build: gm_paths_strokes,
        },
        GmScene {
            name: "clips",
            width: 192,
            height: 128,
            tolerance: Tolerance::new(2, 0.015).with_max_mean_error(0.6),
            build: gm_clips,
        },
        GmScene {
            name: "blend_modes",
            width: 192,
            height: 128,
            tolerance: Tolerance::new(3, 0.01).with_max_mean_error(0.5),
            build: gm_blend_modes,
        },
        GmScene {
            name: "shaders_and_paint",
            width: 192,
            height: 128,
            tolerance: Tolerance::new(2, 0.01).with_max_mean_error(0.5),
            build: gm_shaders_and_paint,
        },
        GmScene {
            name: "color_filters_and_effects",
            width: 192,
            height: 128,
            tolerance: Tolerance::new(3, 0.015).with_max_mean_error(0.6),
            build: gm_color_filters_and_effects,
        },
        GmScene {
            name: "images_and_nine_patch",
            width: 192,
            height: 128,
            tolerance: Tolerance::new(3, 0.015).with_max_mean_error(0.6),
            build: gm_images_and_nine_patch,
        },
        GmScene {
            name: "text_blob",
            width: 192,
            height: 128,
            tolerance: Tolerance::new(3, 0.02).with_max_mean_error(0.8),
            build: gm_text_blob,
        },
        GmScene {
            name: "vertices_picture_shadow",
            width: 192,
            height: 128,
            tolerance: Tolerance::new(3, 0.015).with_max_mean_error(0.6),
            build: gm_vertices_picture_shadow,
        },
    ]
}

fn c(hex: u32) -> Color {
    Color::srgb(hex)
}

fn ca(r: u8, g: u8, b: u8, a: u8) -> Color {
    Color::srgba_u8(r, g, b, a)
}

fn gm_save_restore_transforms() -> Picture {
    let mut r = Recorder::new(192.0, 128.0);
    r.draw_color(c(0x181c24), BlendMode::Normal);

    let mark = r.save();
    r.translate(10.0, 12.0);
    r.draw_rect([0.0, 0.0, 32.0, 28.0], Paint::fill(c(0xe05a47)));
    r.save();
    r.translate(46.0, 0.0);
    r.scale(1.5, 0.8);
    r.draw_rect([0.0, 0.0, 24.0, 35.0], Paint::fill(c(0x4ea8de)));
    r.restore_to_count(mark);

    r.save();
    r.rotate_about(25.0, [130.0, 28.0]);
    r.draw_rect([112.0, 14.0, 148.0, 42.0], Paint::fill(c(0x52b788)));
    r.restore();

    r.save();
    r.translate(14.0, 68.0);
    r.skew(0.35, 0.0);
    r.draw_rect([0.0, 0.0, 34.0, 32.0], Paint::fill(c(0xf4a261)));
    r.restore();

    // 3x3 perspective concat
    r.save();
    r.translate(74.0, 66.0);
    r.concat(Matrix::from_row_major([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.008, 0.0, 1.0]));
    r.draw_rect([0.0, 0.0, 42.0, 36.0], Paint::fill(c(0xb565f7)));
    r.restore();

    // 4x4 row-major concat
    r.save();
    r.concat_44([
        1.0, 0.0, 0.0, 134.0, //
        0.15, 1.0, 0.0, 64.0, //
        0.0, 0.0, 1.0, 0.0, //
        0.0, 0.0, 0.0, 1.0,
    ]);
    r.draw_rect([0.0, 0.0, 32.0, 28.0], Paint::fill(c(0xe9c46a)));
    r.restore();

    // setMatrix overrides any active CTM
    r.save();
    r.translate(500.0, 500.0);
    r.set_matrix(Matrix::translate(160.0, 10.0));
    r.draw_rect([0.0, 0.0, 22.0, 22.0], Paint::fill(c(0xf72585)));
    r.restore();

    r.finish()
}

fn gm_shapes_basic() -> Picture {
    let mut r = Recorder::new(192.0, 128.0);
    r.draw_color(c(0x161920), BlendMode::Normal);

    r.draw_rect([8.0, 8.0, 40.0, 40.0], Paint::fill(c(0xef476f)));
    r.draw_rrect(
        RRect::from_rect_circular([48.0, 8.0, 88.0, 40.0], [10.0, 4.0, 12.0, 0.0]),
        Paint::fill(c(0xffd166)),
    );
    r.draw_rrect(
        RRect::from_rect_xy([96.0, 8.0, 136.0, 40.0], 14.0, 7.0),
        Paint::fill(c(0x06d6a0)),
    );
    r.draw_drrect(
        RRect::from_rect_xy([144.0, 8.0, 184.0, 44.0], 10.0, 10.0),
        RRect::from_rect_xy([152.0, 16.0, 176.0, 36.0], 4.0, 4.0),
        Paint::fill(c(0x118ab2)),
    );

    r.draw_oval([8.0, 52.0, 52.0, 80.0], Paint::fill(c(0x8338ec)));
    r.draw_circle([76.0, 66.0], 15.0, Paint::fill(c(0x3a86ff)));
    r.draw_arc([100.0, 50.0, 136.0, 86.0], -30.0, 220.0, true, Paint::fill(c(0xfb5607)));
    r.draw_arc(
        [144.0, 50.0, 180.0, 86.0],
        15.0,
        240.0,
        false,
        Paint::stroke(c(0xffbe0b), 3.0).with_stroke_cap(LineCap::Round),
    );

    r.draw_line(
        [10.0, 96.0],
        [54.0, 118.0],
        Paint::stroke(c(0x90e0ef), 4.0).with_stroke_cap(LineCap::Round),
    );
    r.draw_points(
        PointMode::Points,
        vec![[68.0, 102.0], [80.0, 112.0], [92.0, 102.0]],
        Paint::stroke(c(0xff006e), 6.0).with_stroke_cap(LineCap::Round),
    );
    r.draw_points(
        PointMode::Lines,
        vec![[106.0, 96.0], [122.0, 118.0], [122.0, 96.0], [106.0, 118.0]],
        Paint::stroke(c(0x80ed99), 2.5),
    );
    r.draw_points(
        PointMode::Polygon,
        vec![[138.0, 116.0], [154.0, 96.0], [170.0, 116.0], [184.0, 100.0]],
        Paint::stroke(c(0xf7ede2), 2.0),
    );
    r.finish()
}

fn star_path(cx: f32, cy: f32, radius: f32) -> Path {
    let mut pts = Vec::with_capacity(5);
    for i in 0..5 {
        let a = (-90.0 + (i * 144) as f32).to_radians();
        pts.push([cx + a.cos() * radius, cy + a.sin() * radius]);
    }
    Path::new().polygon(pts)
}

fn gm_paths_fill_rules() -> Picture {
    let mut r = Recorder::new(192.0, 128.0);
    r.draw_color(c(0x1b1f2a), BlendMode::Normal);

    let rules = [
        (FillRule::NonZero, [6.0, 6.0, 90.0, 60.0], 0x4cc9f0),
        (FillRule::EvenOdd, [102.0, 6.0, 186.0, 60.0], 0xf72585),
        (FillRule::InverseNonZero, [6.0, 68.0, 90.0, 122.0], 0x72efdd),
        (FillRule::InverseEvenOdd, [102.0, 68.0, 186.0, 122.0], 0xffb703),
    ];
    for (rule, cell, col) in rules {
        r.save();
        r.clip_rect(cell, ClipOp::Intersect, true);
        let cx = (cell[0] + cell[2]) * 0.5;
        let cy = (cell[1] + cell[3]) * 0.5;
        r.draw_path(star_path(cx, cy, 22.0), rule, Paint::fill(c(col)));
        r.restore();
    }
    // Also exercise quad, conic, and cubic curves inside a small badge.
    let curve = Path::new()
        .move_to([86.0, 64.0])
        .quad_to([96.0, 46.0], [106.0, 64.0])
        .conic_to([106.0, 78.0], [96.0, 78.0], 0.707)
        .cubic_to([88.0, 78.0], [86.0, 70.0], [86.0, 64.0])
        .close();
    r.draw_path(curve, FillRule::NonZero, Paint::fill(c(0xffffff)));
    r.finish()
}

fn gm_paths_strokes() -> Picture {
    let mut r = Recorder::new(192.0, 128.0);
    r.draw_color(c(0x14171f), BlendMode::Normal);

    let caps = [(LineCap::Butt, 18.0, 0xff595e), (LineCap::Round, 38.0, 0xffca3a), (LineCap::Square, 58.0, 0x8ac926)];
    for (cap, y, col) in caps {
        let p = Path::new().move_to([16.0, y]).line_to([76.0, y]);
        r.draw_path(p, FillRule::NonZero, Paint::stroke(c(col), 8.0).with_stroke_cap(cap));
    }

    let joins = [(LineJoin::Miter, 102.0, 0x1982c4), (LineJoin::Round, 134.0, 0x6a4c93), (LineJoin::Bevel, 166.0, 0x4cc9f0)];
    for (join, x, col) in joins {
        let p = Path::new().move_to([x - 10.0, 56.0]).line_to([x, 16.0]).line_to([x + 10.0, 56.0]);
        r.draw_path(p, FillRule::NonZero, Paint::stroke(c(col), 7.0).with_stroke_join(join));
    }

    // Hairline + dashed stroke
    let hair = Path::new().move_to([12.0, 82.0]).line_to([180.0, 82.0]);
    r.draw_path(hair, FillRule::NonZero, Paint::hairline(c(0xe0fbfc)));
    let dashed = Path::new().move_to([12.0, 98.0]).line_to([112.0, 98.0]);
    r.draw_path(
        dashed,
        FillRule::NonZero,
        Paint::stroke(c(0xf4a261), 4.0).with_path_effect(PathEffect::dash(vec![10.0, 5.0], 2.0)),
    );

    // Translucent StrokeAndFill (no double-blended overlap)
    let tri = Path::new().polygon(vec![[132.0, 118.0], [156.0, 92.0], [180.0, 118.0]]);
    r.draw_path(
        tri,
        FillRule::NonZero,
        Paint::fill(ca(100, 220, 180, 160))
            .with_style(PaintStyle::StrokeAndFill)
            .with_stroke_width(6.0)
            .with_stroke_join(LineJoin::Round),
    );
    r.finish()
}

fn gm_clips() -> Picture {
    let mut r = Recorder::new(192.0, 128.0);
    r.draw_color(c(0x1e222d), BlendMode::Normal);

    // clipRect Intersect + Difference
    r.save();
    r.clip_rect([8.0, 8.0, 56.0, 56.0], ClipOp::Intersect, true);
    r.draw_color(c(0xe63946), BlendMode::Normal);
    r.restore();

    r.save();
    r.clip_rect([72.0, 8.0, 120.0, 56.0], ClipOp::Intersect, true);
    r.clip_rect([84.0, 20.0, 108.0, 44.0], ClipOp::Difference, true);
    r.draw_color(c(0x457b9d), BlendMode::Normal);
    r.restore();

    // clipRRect Intersect + Difference
    r.save();
    r.clip_rrect(RRect::from_rect_xy([136.0, 8.0, 184.0, 56.0], 14.0, 14.0), ClipOp::Intersect, true);
    r.draw_color(c(0x2a9d8f), BlendMode::Normal);
    r.restore();

    r.save();
    r.clip_rect([8.0, 72.0, 56.0, 120.0], ClipOp::Intersect, true);
    r.clip_rrect(RRect::from_rect_xy([18.0, 82.0, 46.0, 110.0], 10.0, 10.0), ClipOp::Difference, true);
    r.draw_color(c(0xe9c46a), BlendMode::Normal);
    r.restore();

    // clipPath Intersect + Difference
    r.save();
    r.clip_path(star_path(96.0, 96.0, 24.0), FillRule::EvenOdd, ClipOp::Intersect, true);
    r.draw_color(c(0xf4a261), BlendMode::Normal);
    r.restore();

    r.save();
    r.clip_rect([136.0, 72.0, 184.0, 120.0], ClipOp::Intersect, true);
    let diamond = Path::new().polygon(vec![[160.0, 78.0], [178.0, 96.0], [160.0, 114.0], [142.0, 96.0]]);
    r.clip_path(diamond, FillRule::NonZero, ClipOp::Difference, true);
    r.draw_color(c(0xb565f7), BlendMode::Normal);
    r.restore();

    r.finish()
}

fn gm_blend_modes() -> Picture {
    let mut r = Recorder::new(192.0, 128.0);
    r.draw_color(c(0x20242e), BlendMode::Normal);

    // Fixed-function and programmable blend modes on opaque overlapping swatches inside isolated
    // integer-aligned tiles so CPU and GPU compare cleanly.
    let modes = [
        BlendMode::Normal,
        BlendMode::PlusLighter,
        BlendMode::Multiply,
        BlendMode::Screen,
        BlendMode::Darken,
        BlendMode::Lighten,
        BlendMode::DstOver,
        BlendMode::SrcAtop,
        BlendMode::DstOut,
        BlendMode::Xor,
        BlendMode::SrcIn,
        BlendMode::DstIn,
        BlendMode::Clear,
        BlendMode::Src,
        BlendMode::Dst,
        BlendMode::SrcOut,
        BlendMode::DstAtop,
        BlendMode::Modulate,
        BlendMode::Exclusion,
        BlendMode::Difference,
        BlendMode::Overlay,
        BlendMode::HardLight,
        BlendMode::SoftLight,
        BlendMode::ColorDodge,
    ];
    for (i, &mode) in modes.iter().enumerate() {
        let col = (i % 6) as f32;
        let row = (i / 6) as f32;
        let x = 4.0 + col * 31.0;
        let y = 4.0 + row * 30.0;
        r.save_layer(SaveLayerRec::new(Some([x, y, x + 28.0, y + 26.0])));
        r.draw_rect([x, y, x + 20.0, y + 20.0], Paint::fill(c(0x3a86ff)));
        r.draw_rect(
            [x + 8.0, y + 6.0, x + 28.0, y + 26.0],
            Paint::fill(c(0xff595e)).with_blend_mode(mode),
        );
        r.restore();
    }
    r.finish()
}

fn gm_shaders_and_paint() -> Picture {
    let mut r = Recorder::new(192.0, 128.0);
    // drawPaint background linear gradient
    let bg = PaintShader::Gradient {
        kind: GradientKind::Linear { start: [0.0, 0.0], end: [192.0, 128.0] },
        stops: vec![
            GradientStop::new(0.0, [0.1, 0.12, 0.2, 1.0]),
            GradientStop::new(1.0, [0.22, 0.14, 0.28, 1.0]),
        ],
        tile: TileMode::Clamp,
        interpolation: GradientInterpolation::Unpremul,
        local_matrix: LocalMatrix::IDENTITY,
    };
    r.draw_paint(Paint::fill(Color::WHITE).with_shader(bg));

    let stops = vec![
        GradientStop::new(0.0, [0.98, 0.3, 0.35, 1.0]),
        GradientStop::new(0.5, [0.98, 0.85, 0.25, 1.0]),
        GradientStop::new(1.0, [0.2, 0.75, 0.95, 1.0]),
    ];

    // Linear Repeat
    r.draw_rect(
        [8.0, 8.0, 60.0, 56.0],
        Paint::fill(Color::WHITE).with_shader(PaintShader::Gradient {
            kind: GradientKind::Linear { start: [8.0, 8.0], end: [34.0, 8.0] },
            stops: stops.clone(),
            tile: TileMode::Repeat,
            interpolation: GradientInterpolation::Unpremul,
            local_matrix: LocalMatrix::IDENTITY,
        }),
    );
    // Radial Mirror on circle
    r.draw_circle(
        [96.0, 32.0],
        24.0,
        Paint::fill(Color::WHITE).with_shader(PaintShader::Gradient {
            kind: GradientKind::Radial { center: [96.0, 32.0], radius: 14.0 },
            stops: stops.clone(),
            tile: TileMode::Mirror,
            interpolation: GradientInterpolation::Unpremul,
            local_matrix: LocalMatrix::IDENTITY,
        }),
    );
    // Sweep
    r.draw_rect(
        [132.0, 8.0, 184.0, 56.0],
        Paint::fill(Color::WHITE).with_shader(PaintShader::Gradient {
            kind: GradientKind::Sweep { center: [158.0, 32.0], start_angle_deg: 0.0, end_angle_deg: 360.0 },
            stops: stops.clone(),
            tile: TileMode::Clamp,
            interpolation: GradientInterpolation::Unpremul,
            local_matrix: LocalMatrix::IDENTITY,
        }),
    );
    // Two-point conical + Decal
    r.draw_rect(
        [8.0, 68.0, 88.0, 120.0],
        Paint::fill(Color::WHITE).with_shader(PaintShader::Gradient {
            kind: GradientKind::TwoPointConical {
                start: [26.0, 94.0],
                start_radius: 6.0,
                end: [62.0, 94.0],
                end_radius: 22.0,
            },
            stops: stops.clone(),
            tile: TileMode::Decal,
            interpolation: GradientInterpolation::Unpremul,
            local_matrix: LocalMatrix::IDENTITY,
        }),
    );
    // Composed shader + ColorFilter
    let lin = PaintShader::Gradient {
        kind: GradientKind::Linear { start: [104.0, 68.0], end: [184.0, 120.0] },
        stops,
        tile: TileMode::Clamp,
        interpolation: GradientInterpolation::Unpremul,
        local_matrix: LocalMatrix::IDENTITY,
    };
    let composed = PaintShader::WithColorFilter {
        shader: Box::new(PaintShader::Compose {
            dst: Box::new(lin),
            src: Box::new(PaintShader::Color([0.2, 0.2, 0.2, 0.5])),
            mode: BlendMode::Screen,
        }),
        filter: ColorFilter::Lighting { mul: [1.0, 0.85, 1.0], add: [0.05, 0.0, 0.05] },
    };
    r.draw_rrect(
        RRect::from_rect_xy([104.0, 68.0, 184.0, 120.0], 10.0, 10.0),
        Paint::fill(Color::WHITE).with_shader(composed),
    );
    r.finish()
}

fn gm_color_filters_and_effects() -> Picture {
    let mut r = Recorder::new(192.0, 128.0);
    r.draw_color(c(0x181c24), BlendMode::Normal);

    // All 4 BlurStyle mask filters
    let styles = [
        (BlurStyle::Normal, 14.0, 0xff595e),
        (BlurStyle::Solid, 60.0, 0xffca3a),
        (BlurStyle::Outer, 106.0, 0x8ac926),
        (BlurStyle::Inner, 152.0, 0x4cc9f0),
    ];
    for (style, x, col) in styles {
        r.draw_rect([x, 18.0, x + 26.0, 44.0], Paint::fill(c(col)).with_blur(style, 3.0));
    }

    // saveLayer with ColorFilter (invert) + alpha
    r.save_layer(
        SaveLayerRec::new(Some([12.0, 72.0, 56.0, 114.0]))
            .with_alpha(0.85)
            .with_color_filter(ColorFilter::Matrix(ColorMatrix::invert(1.0))),
    );
    r.draw_rect([12.0, 72.0, 56.0, 114.0], Paint::fill(c(0xff3333)));
    r.restore();

    // saveLayer with anisotropic blur RenderEffect
    r.save_layer(
        SaveLayerRec::new(Some([72.0, 76.0, 112.0, 110.0])).with_effect(RenderEffect::Blur {
            sigma_x: 4.0,
            sigma_y: 1.0,
            tile: TileMode::Decal,
        }),
    );
    r.draw_rect([80.0, 80.0, 104.0, 106.0], Paint::fill(c(0x72efdd)));
    r.restore();

    // saveLayer with DropShadow + Offset chain
    let chain = RenderEffectChain::new()
        .then(RenderEffect::DropShadow {
            dx: 4.0,
            dy: 4.0,
            sigma_x: 2.0,
            sigma_y: 2.0,
            color: [0.0, 0.0, 0.0, 0.8],
            shadow_only: false,
        })
        .then(RenderEffect::Offset { dx: 2.0, dy: 0.0 });
    r.save_layer(SaveLayerRec::new(Some([136.0, 76.0, 172.0, 108.0])).with_render_effect(chain));
    r.draw_rect([136.0, 76.0, 166.0, 104.0], Paint::fill(c(0xf72585)));
    r.restore();

    r.finish()
}

fn make_checker_image() -> ImageData {
    let (w, h) = (16u32, 16u32);
    let mut px = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let at = ((y * w + x) * 4) as usize;
            let border = x < 3 || y < 3 || x >= w - 3 || y >= h - 3;
            let col = if border {
                [240, 180, 60, 255]
            } else if ((x / 4) + (y / 4)) % 2 == 0 {
                [70, 160, 240, 255]
            } else {
                [220, 70, 130, 255]
            };
            px[at..at + 4].copy_from_slice(&col);
        }
    }
    ImageData { width: w, height: h, rgba_premul: Arc::from(px) }
}

fn gm_images_and_nine_patch() -> Picture {
    let mut r = Recorder::new(192.0, 128.0);
    r.draw_color(c(0x191d26), BlendMode::Normal);
    let img = r.add_image(make_checker_image());

    r.draw_image(img, 8.0, 8.0, ImageSampling::NEAREST, None);
    r.draw_image_rect(img, None, [32.0, 8.0, 64.0, 40.0], ImageSampling::NEAREST, None);
    r.draw_image_rect(
        img,
        Some([0.0, 0.0, 32.0, 32.0]),
        [72.0, 8.0, 112.0, 48.0],
        ImageSampling::NEAREST.with_tile_mode(TileMode::Repeat, TileMode::Mirror),
        None,
    );
    r.draw_image_rect(
        img,
        None,
        [120.0, 8.0, 152.0, 40.0],
        ImageSampling::LINEAR,
        Some(Paint::fill(Color::WHITE).with_color_filter(ColorFilter::Matrix(ColorMatrix::grayscale(1.0)))),
    );
    r.save();
    r.rotate_about(20.0, [172.0, 26.0]);
    r.draw_image_rect(img, None, [160.0, 14.0, 184.0, 38.0], ImageSampling::LINEAR, None);
    r.restore();

    // Nine-patch (preserves 3px gold border)
    r.draw_image_nine(img, [3, 3, 13, 13], [8.0, 64.0, 92.0, 118.0], ShaderSampling::Nearest, None);

    // Lattice with fixed-color center cell
    let mut lattice = ImageLattice::from_nine_patch([3, 3, 13, 13]);
    lattice.rect_types = vec![LatticeRectType::Default; 9];
    lattice.rect_types[4] = LatticeRectType::FixedColor;
    lattice.colors = vec![Color::BLACK; 9];
    lattice.colors[4] = c(0x2ec4b6);
    r.draw_image_lattice(img, lattice, [104.0, 64.0, 184.0, 118.0], ShaderSampling::Nearest, None);

    r.finish()
}

fn make_mono_run(text: &str, size: f32, bold: bool, skew_x: Option<f32>) -> GlyphRun {
    let blob = FontBlob::from_static(PLEX_MONO);
    let mut glyphs = Vec::new();
    if let Ok(fr) = rune_font::FontRef::from_index(PLEX_MONO, 0)
        && let Ok(cmap) = fr.cmap()
    {
        let adv = size * 0.6;
        for (i, ch) in text.chars().enumerate() {
            if let Some(gid) = cmap.map(ch) {
                glyphs.push(ExternalGlyph { glyph_id: gid.to_u16(), pos: [i as f32 * adv, 0.0] });
            }
        }
    }
    let mut run = GlyphRun::new(blob, size, glyphs);
    run.unhinted = true;
    run.subpixel_y = true;
    run.fake_bold = bold;
    run.skew_x = skew_x;
    run
}

fn gm_text_blob() -> Picture {
    let mut r = Recorder::new(192.0, 128.0);
    r.draw_color(c(0x161a22), BlendMode::Normal);

    r.draw_text_blob(
        TextBlob::from_run(make_mono_run("RUNE SKOPS", 20.0, false, None)),
        [12.0, 32.0],
        Paint::fill(c(0xf1faee)),
    );
    r.draw_text_blob(
        TextBlob::from_run(make_mono_run("BOLD SKEW", 18.0, true, Some(-0.22))),
        [12.0, 64.0],
        Paint::fill(c(0x4cc9f0)),
    );
    r.save();
    r.translate(12.0, 98.0);
    r.scale(1.25, 1.25);
    r.draw_text_blob(
        TextBlob::from_run(make_mono_run("SCALED", 16.0, false, None)),
        [0.0, 0.0],
        Paint::fill(c(0xffd166)),
    );
    r.restore();

    r.finish()
}

fn gm_vertices_picture_shadow() -> Picture {
    let mut r = Recorder::new(192.0, 128.0);
    r.draw_color(c(0xe8ecf2), BlendMode::Normal);

    // drawShadow (ambient + spot) beneath a rounded card
    let card = RRect::from_rect_xy([16.0, 20.0, 84.0, 72.0], 8.0, 8.0);
    r.draw_shadow(ShadowRec {
        path: card.to_path(1.0),
        z_plane: [0.0, 0.0, 12.0],
        light_pos: [30.0, 0.0, 120.0],
        light_radius: 40.0,
        ambient_color: ca(0, 0, 0, 55),
        spot_color: ca(0, 0, 0, 95),
        transparent_occluder: false,
    });
    r.draw_rrect(card, Paint::fill(c(0xffffff)));

    // drawVertices (indexed Triangles + TriangleFan)
    r.draw_vertices(
        Vertices {
            mode: VertexMode::Triangles,
            positions: vec![[106.0, 18.0], [146.0, 18.0], [146.0, 58.0], [106.0, 58.0]],
            colors: vec![c(0xef476f), c(0xffd166), c(0x06d6a0), c(0x118ab2)],
            indices: vec![0, 1, 2, 0, 2, 3],
        },
        BlendMode::Modulate,
        Paint::fill(Color::WHITE),
    );
    r.draw_vertices(
        Vertices {
            mode: VertexMode::TriangleFan,
            positions: vec![[168.0, 38.0], [182.0, 38.0], [175.0, 52.0], [156.0, 48.0], [160.0, 24.0]],
            colors: vec![c(0x8338ec), c(0x3a86ff), c(0xff006e), c(0xfb5607), c(0xffbe0b)],
            indices: Vec::new(),
        },
        BlendMode::Modulate,
        Paint::fill(Color::WHITE),
    );

    // Nested drawPicture with matrix & paint
    let mut sub = Recorder::new(40.0, 28.0);
    sub.draw_rrect(RRect::from_rect_xy([0.0, 0.0, 40.0, 28.0], 6.0, 6.0), Paint::fill(c(0x3a86ff)));
    sub.draw_circle([20.0, 14.0], 8.0, Paint::fill(c(0xffbe0b)));
    let pic = Arc::new(sub.finish());

    r.draw_picture(Arc::clone(&pic), Some(Matrix::translate(20.0, 88.0)), None);
    r.draw_picture(
        pic,
        Some(Matrix::translate(110.0, 88.0).pre_concat(Matrix::scale(1.4, 1.0))),
        Some(Paint::fill(ca(255, 255, 255, 180))),
    );
    r.finish()
}
