//! Pre-rasterization [`PaintCommand::Text`] emission for provider-measured
//! [`crate::text::CustomTextLayout`] leaves and placeholders in [`Runtime::frame_snapshot`].

use super::{RunDeco, clamp_utf8_range};
use super::super::*;

#[inline]
fn finite_or_zero(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

#[inline]
fn non_neg_finite(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn emit_custom_runs(
    rec: &mut SnapshotRecorder,
    custom: &crate::text::CustomTextLayout,
    max_lines: usize,
    origin_px: [f32; 2],
    tk: f32,
    inv_s: f32,
    clip: [f32; 4],
    element_index: Option<usize>,
    key: &Option<Arc<str>>,
    display: &Arc<str>,
    base_style: crate::TextStyle,
    base_family: &Arc<str>,
    base_color: Color,
    o: f32,
    redacted: bool,
    placeholder: bool,
    color_at_byte: &dyn Fn(usize, Option<Color>) -> Option<Color>,
    deco_at_byte: &dyn Fn(usize, bool) -> RunDeco,
    link_at_byte: &dyn Fn(usize) -> Option<Arc<str>>,
) {
    if clip[2] <= clip[0] || clip[3] <= clip[1] {
        return;
    }
    let cs_tk = custom.scale * tk;
    let lines = if max_lines > 0 && custom.measured.lines.len() > max_lines {
        &custom.measured.lines[..max_lines]
    } else {
        &custom.measured.lines
    };
    for (line_index, line) in lines.iter().enumerate() {
        let top_pt = finite_or_zero(line.top);
        let height_pt = non_neg_finite(line.height);
        let line_top = origin_px[1] + top_pt * cs_tk;
        let line_bot = origin_px[1] + (top_pt + height_pt) * cs_tk;
        if line_bot < clip[1] || line_top > clip[3] {
            continue;
        }
        let baseline_y = (origin_px[1] + finite_or_zero(line.baseline) * cs_tk) * inv_s;

        if line.clusters.is_empty() {
            let line_bytes = clamp_utf8_range(display, line.bytes.start, line.bytes.end);
            if line_bytes.is_empty() || matches!(&display[line_bytes.clone()], "\n" | "\r" | "\r\n") {
                continue;
            }
            let start_pt = if line.carets.is_empty() {
                0.0
            } else {
                line.carets.iter().map(|c| finite_or_zero(c.x)).fold(f32::INFINITY, f32::min)
            };
            let adv_pt = non_neg_finite(line.full_advance).max(non_neg_finite(line.advance));
            let line_x0_px = origin_px[0] + start_pt * cs_tk;
            let line_adv_px = adv_pt * cs_tk;
            if line_x0_px + line_adv_px < clip[0] || line_x0_px > clip[2] {
                continue;
            }
            let Some(cl_color) = color_at_byte(line_bytes.start, Some(base_color))
                .map(|c| scale_color_alpha(c, o))
            else {
                continue;
            };
            let deco = deco_at_byte(line_bytes.start, false);
            let link_url = link_at_byte(line_bytes.start);
            rec.push(PaintCommand::Text(PaintTextRun::from_fields(rune_runtime::runtime::paint::build::snapshot::types::PaintTextRunFields {
                element_index,
                key: key.clone(),
                line_index,
                display: display.clone(),
                bytes: line_bytes.clone(),
                baseline_origin: [line_x0_px * inv_s, baseline_y],
                style: base_style,
                resolved_family: base_family.clone(),
                color: cl_color,
                underline: deco.underline,
                strikethrough: deco.strikethrough,
                overline: deco.overline,
                link_url,
                rtl: false,
                redacted,
                placeholder,
                marker: false,
                clusters: vec![PaintCluster {
                    bytes: line_bytes,
                    x: 0.0,
                    advance: line_adv_px * inv_s,
                }],
            })));
            continue;
        }

        let (mut lx0, mut lx1) = (f32::INFINITY, f32::NEG_INFINITY);
        for cl in &line.clusters {
            let a = finite_or_zero(cl.x.start);
            let b = finite_or_zero(cl.x.end);
            lx0 = lx0.min(a.min(b));
            lx1 = lx1.max(a.max(b));
        }
        let line_x0_px = origin_px[0] + lx0 * cs_tk;
        let line_x1_px = origin_px[0] + lx1 * cs_tk;
        if line_x1_px < clip[0] || line_x0_px > clip[2] {
            continue;
        }

        let mut cur_style: Option<(Color, RunDeco)> = None;
        let mut cur_link: Option<Arc<str>> = None;
        let mut cur_x_px: f32 = 0.0;
        let mut cur_start: usize = usize::MAX;
        let mut cur_end: usize = 0;
        let mut clusters: Vec<PaintCluster> = Vec::new();

        let flush = |rec: &mut SnapshotRecorder,
                     cur_style: &mut Option<(Color, RunDeco)>,
                     cur_link: &mut Option<Arc<str>>,
                     cur_x_px: f32,
                     cur_start: &mut usize,
                     cur_end: &mut usize,
                     clusters: &mut Vec<PaintCluster>| {
            let Some((c, deco)) = cur_style.take() else {
                *cur_link = None;
                return;
            };
            let link_url = cur_link.take();
            if clusters.is_empty() {
                return;
            }
            let bytes = if *cur_start <= *cur_end {
                clamp_utf8_range(display, *cur_start, *cur_end)
            } else {
                0..0
            };
            rec.push(PaintCommand::Text(PaintTextRun::from_fields(rune_runtime::runtime::paint::build::snapshot::types::PaintTextRunFields {
                element_index,
                key: key.clone(),
                line_index,
                display: display.clone(),
                bytes,
                baseline_origin: [cur_x_px * inv_s, baseline_y],
                style: base_style,
                resolved_family: base_family.clone(),
                color: c,
                underline: deco.underline,
                strikethrough: deco.strikethrough,
                overline: deco.overline,
                link_url,
                rtl: false,
                redacted,
                placeholder,
                marker: false,
                clusters: std::mem::take(clusters),
            })));
            *cur_start = usize::MAX;
            *cur_end = 0;
        };

        for cl in &line.clusters {
            let disp_r = clamp_utf8_range(display, cl.bytes.start, cl.bytes.end);
            if disp_r.is_empty() || matches!(&display[disp_r.clone()], "\n" | "\r" | "\r\n") {
                continue;
            }
            let a = finite_or_zero(cl.x.start);
            let b = finite_or_zero(cl.x.end);
            let lo = a.min(b);
            let hi = a.max(b);
            let cl_x_px = origin_px[0] + lo * cs_tk;
            let cl_adv_px = (hi - lo) * cs_tk;
            let resolved = color_at_byte(disp_r.start, Some(base_color))
                .map(|c| scale_color_alpha(c, o));
            let Some(cl_color) = resolved else {
                flush(rec, &mut cur_style, &mut cur_link, cur_x_px, &mut cur_start, &mut cur_end, &mut clusters);
                continue;
            };
            let cl_deco = deco_at_byte(disp_r.start, false);
            let cl_link = link_at_byte(disp_r.start);
            if cur_style.is_some_and(|prev| prev != (cl_color, cl_deco) || cur_link != cl_link) {
                flush(rec, &mut cur_style, &mut cur_link, cur_x_px, &mut cur_start, &mut cur_end, &mut clusters);
            }
            if cur_style.is_none() {
                cur_style = Some((cl_color, cl_deco));
                cur_link = cl_link;
                cur_x_px = cl_x_px;
            }
            let rel_x_pt = (cl_x_px - cur_x_px) * inv_s;
            cur_start = cur_start.min(disp_r.start);
            cur_end = cur_end.max(disp_r.end);
            clusters.push(PaintCluster {
                bytes: disp_r,
                x: rel_x_pt,
                advance: cl_adv_px * inv_s,
            });
        }
        flush(rec, &mut cur_style, &mut cur_link, cur_x_px, &mut cur_start, &mut cur_end, &mut clusters);
    }
}
