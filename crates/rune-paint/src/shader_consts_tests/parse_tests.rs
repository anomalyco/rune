//! Extracts canonical shader constants and ABI parameters from Rune's `shaders/*.wgsl` to
//! verify checked-in `src/shader_consts.rs` inside `cargo test -p rune-paint --lib`.

#![forbid(unsafe_code)]

use std::fmt::Write as _;

use super::{
    FS_ENTRY, capture_all, capture_once, capture_unique, kind_between, parse_bool, parse_decl,
    parse_f32, parse_u32, parse_vertex_locations, require_location, strip_comments, unique_kind_in,
    wgsl_block,
};

pub(super) struct WgslSources<'a> {
    pub(super) dir: &'a str,
    pub(super) clip: &'a str,
    pub(super) shader: &'a str,
    pub(super) outline: &'a str,
    pub(super) layer_blur: &'a str,
    pub(super) backdrop_blur: &'a str,
    pub(super) backdrop_composite: &'a str,
}

pub(super) fn parse_shader_consts(src: &WgslSources<'_>) -> String {
    // 1. clip.wgsl
    let clip_path_buf = format!("{}/clip.wgsl", src.dir);
    let clip_path = clip_path_buf.as_str();
    let clip_code = strip_comments(src.clip);
    let continuous_k = parse_decl(clip_path, &clip_code, "const", "CONTINUOUS_K", "f32");
    let (_, continuous_k_lit) = parse_f32(clip_path, "CONTINUOUS_K", &continuous_k.raw_value);
    let sd_cont = wgsl_block(clip_path, &clip_code, "fn", "sd_continuous");
    let (_, continuous_pi_lit) = parse_f32(
        clip_path,
        "CONTINUOUS_PI",
        capture_once(clip_path, "sd_continuous pi", &sd_cont, "atan2(v.y, v.x) * (4.0 / {}) - 1.0;")[0],
    );
    let poly_caps = capture_once(clip_path, "sd_continuous poly", &sd_cont, "e * ({} + u2 * ({} + u2 * ({} - {} * u2)))");
    let (_, cp0) = parse_f32(clip_path, "CONTINUOUS_POLY[0]", poly_caps[0]);
    let (_, cp1) = parse_f32(clip_path, "CONTINUOUS_POLY[1]", poly_caps[1]);
    let (_, cp2) = parse_f32(clip_path, "CONTINUOUS_POLY[2]", poly_caps[2]);
    let (cp3_pos, _) = parse_f32(clip_path, "CONTINUOUS_POLY[3]", poly_caps[3]);
    assert!(cp3_pos > 0.0, "{clip_path}: expected positive subtracted term in sd_continuous poly");
    let (_, cp3) = parse_f32(clip_path, "CONTINUOUS_POLY[3]", &format!("-{}", poly_caps[3]));

    let unpack = wgsl_block(clip_path, &clip_code, "fn", "unpack_clip_radii");
    let tag_caps = capture_once(clip_path, "clip radii mixed tag", &unpack, "((w & {}) != {})");
    let clip_radii_mixed_tag = parse_u32(clip_path, "CLIP_RADII_MIXED_TAG mask", tag_caps[0]);
    let tag_cmp = parse_u32(clip_path, "CLIP_RADII_MIXED_TAG value", tag_caps[1]);
    assert_eq!(clip_radii_mixed_tag, tag_cmp, "{clip_path}: unpack_clip_radii tag mask and compare differ");
    let step_caps = capture_once(clip_path, "clip radii step", &unpack, "let step = select({}, {}, (w & {}) != 0u);");
    let (_, clip_fine_lit) = parse_f32(clip_path, "CLIP_RADII_FINE_STEP", step_caps[0]);
    let (_, clip_coarse_lit) = parse_f32(clip_path, "CLIP_RADII_COARSE_STEP", step_caps[1]);
    let clip_radii_coarse_bit = parse_u32(clip_path, "CLIP_RADII_COARSE_BIT", step_caps[2]);
    let clip_radii_continuous_bit = parse_u32(
        clip_path,
        "CLIP_RADII_CONTINUOUS_BIT",
        capture_once(clip_path, "clip radii sign", &unpack, "let sgn = select(1.0, -1.0, (w & {}) != 0u);")[0],
    );
    let lane_caps = capture_once(
        clip_path,
        "clip radii lanes",
        &unpack,
        "f32(w & {}), f32((w >> {}) & {}), f32((w >> {}) & {}), f32((w >> {}) & {}),",
    );
    let lane_masks = [
        parse_u32(clip_path, "lane 0 mask", lane_caps[0]),
        parse_u32(clip_path, "lane 1 mask", lane_caps[2]),
        parse_u32(clip_path, "lane 2 mask", lane_caps[4]),
        parse_u32(clip_path, "lane 3 mask", lane_caps[6]),
    ];
    let lane_shifts = [
        parse_u32(clip_path, "lane 1 shift", lane_caps[1]),
        parse_u32(clip_path, "lane 2 shift", lane_caps[3]),
        parse_u32(clip_path, "lane 3 shift", lane_caps[5]),
    ];
    let clip_radii_lane_mask = lane_masks[0];
    let clip_radii_lane_bits = lane_shifts[0];
    assert!(lane_masks.iter().all(|&m| m == clip_radii_lane_mask), "{clip_path}: inconsistent clip radii lane masks");
    assert_eq!(lane_shifts, [clip_radii_lane_bits, clip_radii_lane_bits * 2, clip_radii_lane_bits * 3],
        "{clip_path}: inconsistent clip radii lane shifts");
    assert_eq!((1u32 << clip_radii_lane_bits) - 1, clip_radii_lane_mask, "{clip_path}: clip radii lane mask/width mismatch");
    let payload_bits = (1u32 << (4 * clip_radii_lane_bits)) - 1;
    assert_eq!(clip_radii_mixed_tag & clip_radii_coarse_bit, 0);
    assert_eq!(clip_radii_mixed_tag & clip_radii_continuous_bit, 0);
    assert_eq!(clip_radii_coarse_bit & clip_radii_continuous_bit, 0);
    assert_eq!((clip_radii_mixed_tag | clip_radii_coarse_bit | clip_radii_continuous_bit) & payload_bits, 0);

    // 2. shader.wgsl
    let shader_path_buf = format!("{}/shader.wgsl", src.dir);
    let shader_path = shader_path_buf.as_str();
    let shader_code = strip_comments(src.shader);
    let shadow_inside = parse_decl(shader_path, &shader_code, "const", "SHADOW_INSIDE", "f32");
    let (_, shadow_inside_lit) = parse_f32(shader_path, "SHADOW_INSIDE", &shadow_inside.raw_value);
    let pinned_kind = parse_decl(shader_path, &shader_code, "const", "PINNED_KIND", "f32");
    let (_, pinned_kind_lit) = parse_f32(shader_path, "PINNED_KIND", &pinned_kind.raw_value);
    assert_eq!(src.shader.matches(FS_ENTRY).count(), 1, "{shader_path}: missing unique fragment entry `{FS_ENTRY}`");

    let struct_in = wgsl_block(shader_path, &shader_code, "struct", "In");
    let in_locs = parse_vertex_locations(shader_path, &struct_in);
    let attr_rect = require_location(shader_path, &in_locs, "rect");
    let attr_radii = require_location(shader_path, &in_locs, "radii");
    let attr_fill = require_location(shader_path, &in_locs, "fill");
    let attr_border = require_location(shader_path, &in_locs, "border");
    let attr_params = require_location(shader_path, &in_locs, "params");
    let attr_uv = require_location(shader_path, &in_locs, "uv");
    let attr_clip = require_location(shader_path, &in_locs, "clip");
    let attr_fade = require_location(shader_path, &in_locs, "fade");
    let uber_attr_count = in_locs.len();

    let base_vs = wgsl_block(shader_path, &shader_code, "fn", "base_vs");
    let rect_grow = capture_once(shader_path, "base_vs default grow", &base_vs, "var grow = {} + i.params.z * {};");
    let (_, grow_rect_pad_lit) = parse_f32(shader_path, "GROW_RECT_PAD", rect_grow[0]);
    let (_, grow_rect_soft_lit) = parse_f32(shader_path, "GROW_RECT_SOFT", rect_grow[1]);
    let shadow_grow = capture_once(shader_path, "base_vs shadow grow", &base_vs, "if (kind > {} && kind < {}) { grow = i.params.z * {} + {}; }");
    let kind_shadow = kind_between(
        shader_path,
        "KIND_SHADOW",
        parse_f32(shader_path, "shadow lo", shadow_grow[0]).0,
        parse_f32(shader_path, "shadow hi", shadow_grow[1]).0,
    );
    let (_, grow_shadow_sigma_lit) = parse_f32(shader_path, "GROW_SHADOW_SIGMA", shadow_grow[2]);
    let (_, grow_shadow_pad_lit) = parse_f32(shader_path, "GROW_SHADOW_PAD", shadow_grow[3]);
    let vs_grow_branches = capture_all(&base_vs, "else if (kind > {} && kind < {}) { grow = {}; }");
    assert_eq!(vs_grow_branches.len(), 3, "{shader_path}: expected 3 grow else-if branches in base_vs");
    let kind_glyph = kind_between(
        shader_path,
        "KIND_GLYPH",
        parse_f32(shader_path, "glyph lo", vs_grow_branches[0][0]).0,
        parse_f32(shader_path, "glyph hi", vs_grow_branches[0][1]).0,
    );
    let (_, grow_glyph_lit) = parse_f32(shader_path, "GROW_GLYPH", vs_grow_branches[0][2]);
    let kind_inset = kind_between(
        shader_path,
        "KIND_INSET",
        parse_f32(shader_path, "inset lo", vs_grow_branches[1][0]).0,
        parse_f32(shader_path, "inset hi", vs_grow_branches[1][1]).0,
    );
    let (grow_flat, grow_flat_lit) = parse_f32(shader_path, "GROW_FLAT", vs_grow_branches[1][2]);
    let flat_span_lo = parse_f32(shader_path, "flat span lo", vs_grow_branches[2][0]).0;
    let flat_span_hi = parse_f32(shader_path, "flat span hi", vs_grow_branches[2][1]).0;
    assert_eq!(parse_f32(shader_path, "flat span grow", vs_grow_branches[2][2]).0, grow_flat);
    let (uber_max_kind, uber_max_kind_lit) = parse_f32(
        shader_path,
        "UBER_MAX_KIND_THRESHOLD",
        capture_once(shader_path, "base_vs max kind", &base_vs, "vec2<f32>(0.0), kind > {});")[0],
    );
    let rot_glyph = capture_once(shader_path, "base_vs rotated glyph", &base_vs, "if (kind > {} && kind < {} && i.params.x != 0.0)");
    assert_eq!(
        kind_between(shader_path, "rotated glyph", parse_f32(shader_path, "rot glyph lo", rot_glyph[0]).0, parse_f32(shader_path, "rot glyph hi", rot_glyph[1]).0),
        kind_glyph,
    );
    let turned_layer = capture_once(shader_path, "base_vs turned layer", &base_vs, "if (kind > {} && kind < {} && i.border.y != 0.0)");
    let kind_layer = kind_between(
        shader_path,
        "KIND_LAYER",
        parse_f32(shader_path, "layer lo", turned_layer[0]).0,
        parse_f32(shader_path, "layer hi", turned_layer[1]).0,
    );

    let fs = wgsl_block(shader_path, &shader_code, "fn", "fs");
    let fs_layer_k = parse_f32(shader_path, "fs layer kind", capture_once(shader_path, "fs layer branch", &fs, "if (fragment_kind(i) == {})")[0]).0;
    assert_eq!(fs_layer_k, f32::from(kind_layer), "{shader_path}: fs layer kind differs from base_vs");
    let layer_additive_bit = parse_u32(
        shader_path,
        "LAYER_ADDITIVE_PARAM",
        capture_once(shader_path, "fs additive flag", &fs, "let additive = (layer_flags & {}) != 0u;")[0],
    );
    let layer_additive_lit = format!("{layer_additive_bit}.0_f32");
    let fs_max_kind = parse_f32(shader_path, "fs max kind", capture_once(shader_path, "fs discard threshold", &fs, "if (kind > {}) { discard; }")[0]).0;
    assert_eq!(fs_max_kind, uber_max_kind, "{shader_path}: base_vs and fs max kind thresholds differ");
    let rect_thr = parse_f32(shader_path, "fs rect threshold", capture_once(shader_path, "fs rect branch", &fs, "if (kind < {}) { let slanted = i.uv.z == 0.0 && i.uv.w < 0.0;")[0]).0;
    let kind_rect_f = parse_f32(shader_path, "fs flat_fill kind", capture_once(shader_path, "fs flat_fill kind", &fs, "let flat_fill = kind == {} &&")[0]).0;
    assert!(kind_rect_f >= 0.0 && kind_rect_f < rect_thr && kind_rect_f.fract() == 0.0, "{shader_path}: inconsistent KIND_RECT");
    let kind_rect = kind_rect_f as u8;
    let kind_glyph_fs = parse_f32(shader_path, "fs gray_mask kind", capture_once(shader_path, "fs gray_mask kind", &fs, "let gray_mask = kind == {} &&")[0]).0;
    assert_eq!(kind_glyph_fs, f32::from(kind_glyph), "{shader_path}: fs glyph kind differs from base_vs");
    let shadow_fs = capture_once(shader_path, "fs shadow branch", &fs, "else if (kind < {}) { let sigma = max(i.params.z, {});");
    assert_eq!(parse_f32(shader_path, "fs shadow threshold", shadow_fs[0]).0, f32::from(kind_shadow) + 0.5);
    let (_, shadow_min_sigma_lit) = parse_f32(shader_path, "SHADOW_MIN_SIGMA", shadow_fs[1]);
    let hi_branch = capture_once(shader_path, "fs high kinds", &fs, "else if (kind > {}) { let d = sd_rounded(screen - center, half, i.radii); if (kind > {}) {");
    let image_lo = parse_f32(shader_path, "fs image lo", hi_branch[0]).0;
    let radial_lo = parse_f32(shader_path, "fs radial lo", hi_branch[1]).0;
    let kind_image = unique_kind_in(shader_path, "KIND_IMAGE", image_lo, f32::from(kind_layer) - 0.5);
    let kind_radial = unique_kind_in(shader_path, "KIND_RADIAL", radial_lo, uber_max_kind);
    let dashed_caps = capture_once(
        shader_path,
        "fs dashed branch",
        &fs,
        "else if (kind > {}) { if (i.uv.w > 0.5) { col = i.fill * deco_line_cov(screen - i.rect.xy, i.rect.zw, i.params.x, i.uv); } else { let soft = max(i.params.z, {}); let bw = i.params.x; let ring =",
    );
    let dashed_lo = parse_f32(shader_path, "fs dashed lo", dashed_caps[0]).0;
    let kind_dashed = unique_kind_in(shader_path, "KIND_DASHED", dashed_lo, radial_lo);
    let kind_layer_end = unique_kind_in(shader_path, "KIND_LAYER_END", f32::from(kind_layer) + 0.5, dashed_lo);
    assert_eq!(flat_span_hi, f32::from(kind_layer_end) + 0.5, "{shader_path}: base_vs flat span upper bound does not match KIND_LAYER_END");
    let seg_caps = capture_once(shader_path, "fs segment branch", &fs, "else if (kind > {} && kind < {}) { col = i.fill * segment(");
    let kind_segment = kind_between(
        shader_path,
        "KIND_SEGMENT",
        parse_f32(shader_path, "segment lo", seg_caps[0]).0,
        parse_f32(shader_path, "segment hi", seg_caps[1]).0,
    );
    assert_eq!(flat_span_lo, f32::from(kind_segment) - 0.5, "{shader_path}: base_vs flat span lower bound does not match KIND_SEGMENT");
    let tri_caps = capture_once(shader_path, "fs triangle branch", &fs, "else if (kind > {} && kind < {}) { col = i.fill * triangle(");
    let kind_triangle = kind_between(
        shader_path,
        "KIND_TRIANGLE",
        parse_f32(shader_path, "triangle lo", tri_caps[0]).0,
        parse_f32(shader_path, "triangle hi", tri_caps[1]).0,
    );
    let inset_grad = capture_once(shader_path, "fs inset/gradient branch", &fs, "else if (kind > {}) { if (kind < {}) { let spread =");
    let inset_lo = parse_f32(shader_path, "fs inset lo", inset_grad[0]).0;
    let inset_hi = parse_f32(shader_path, "fs inset hi", inset_grad[1]).0;
    assert_eq!(kind_between(shader_path, "fs inset", inset_lo, inset_hi), kind_inset);
    let kind_gradient = unique_kind_in(shader_path, "KIND_GRADIENT", inset_hi, f32::from(kind_segment) - 0.5);

    let (_, soft_min_lit) = parse_f32(shader_path, "SOFT_MIN", capture_unique(shader_path, "soft min", &fs, "let soft = max(i.params.z, {});")[0]);
    let radial_open = capture_once(
        shader_path,
        "radial open stop",
        &fs,
        "let lower_open = t0_raw >= {}; let upper_open = t1_raw >= {}; let t0 = select(t0_raw, t0_raw - {}, lower_open); let t1 = select(t1_raw, t1_raw - {}, upper_open);",
    );
    assert_eq!(radial_open[0], radial_open[1], "{shader_path}: radial lower/upper open thresholds differ");
    assert_eq!(radial_open[2], radial_open[3], "{shader_path}: radial lower/upper open offsets differ");
    let (_, radial_open_thr_lit) = parse_f32(shader_path, "RADIAL_OPEN_THRESHOLD", radial_open[0]);
    let (_, radial_open_off_lit) = parse_f32(shader_path, "RADIAL_OPEN_OFFSET", radial_open[2]);
    let (_, radial_stop_eps_lit) = parse_f32(shader_path, "RADIAL_STOP_EPSILON", capture_once(shader_path, "radial stop epsilon", &fs, "t1 <= t0 + {})")[0]);
    let (_, inset_sharp_lit) = parse_f32(shader_path, "INSET_SHARP_SIGMA", capture_once(shader_path, "inset sharp sigma", &fs, "if (i.params.z < {}) { lit = box_cov")[0]);
    let (flag_on, flag_on_lit) = parse_f32(shader_path, "FLAG_ON_THRESHOLD", capture_once(shader_path, "segment round-cap flag", &fs, "segment(screen, i.radii.xy, i.radii.zw, i.params.x, i.params.z > {})")[0]);
    let img_texel = wgsl_block(shader_path, &shader_code, "fn", "image_texel");
    assert_eq!(parse_f32(shader_path, "g.flags.x", capture_once(shader_path, "g.flags.x", &img_texel, "if (g.flags.x > {})")[0]).0, flag_on);
    assert_eq!(parse_f32(shader_path, "g.flags.y", capture_once(shader_path, "g.flags.y", &fs, "if (g.flags.y > {} &&")[0]).0, flag_on);
    let image_flag_premul = parse_u32(
        shader_path,
        "IMAGE_FLAG_PREMULTIPLIED",
        capture_once(shader_path, "image premultiplied bit", &fs, "let premultiplied = (flags & {}) != 0u;")[0],
    );
    let image_flag_tint = parse_u32(
        shader_path,
        "IMAGE_FLAG_TINT",
        capture_once(shader_path, "image tint bit", &fs, "let tinted = (flags & {}) != 0u;")[0],
    );
    let image_flag_nearest = parse_u32(
        shader_path,
        "IMAGE_FLAG_NEAREST",
        capture_once(shader_path, "image nearest bit", &fs, "let nearest = (flags & {}) != 0u;")[0],
    );
    let image_flag_display_p3 = parse_u32(
        shader_path,
        "IMAGE_FLAG_DISPLAY_P3",
        capture_once(shader_path, "image display p3 bit", &fs, "let display_p3 = (flags & {}) != 0u;")[0],
    );
    let image_flag_linear = parse_u32(
        shader_path,
        "IMAGE_FLAG_LINEAR",
        capture_once(shader_path, "image linear bit", &fs, "let linear = (flags & {}) != 0u;")[0],
    );
    let image_flag_bt2020 = parse_u32(
        shader_path,
        "IMAGE_FLAG_BT2020",
        capture_once(shader_path, "image bt2020 bit", &fs, "let bt2020 = (flags & {}) != 0u;")[0],
    );
    let image_flag_invert = parse_u32(
        shader_path,
        "IMAGE_FLAG_INVERT",
        capture_once(shader_path, "image invert bit", &fs, "let invert = (flags & {}) != 0u;")[0],
    );
    let image_flag_opaque = parse_u32(
        shader_path,
        "IMAGE_FLAG_OPAQUE",
        capture_once(shader_path, "image opaque bit", &fs, "let opaque = (flags & {}) != 0u;")[0],
    );
    let wrap_fn = wgsl_block(clip_path, &clip_code, "fn", "wrap_texel");
    let image_wrap_extend = parse_u32(
        shader_path,
        "IMAGE_WRAP_EXTEND",
        capture_once(shader_path, "image wrap extend", &fs, "if (wrap == {}) {")[0],
    );
    let image_wrap_repeat = parse_u32(
        clip_path,
        "IMAGE_WRAP_REPEAT",
        capture_once(clip_path, "image wrap repeat", &wrap_fn, "if (mode == {}) { var m = k % n;")[0],
    );
    let image_wrap_mirror = parse_u32(
        clip_path,
        "IMAGE_WRAP_MIRROR",
        capture_once(clip_path, "image wrap mirror", &wrap_fn, "if (mode == {}) { let p = 2 * n;")[0],
    );
    assert_eq!(
        parse_u32(
            shader_path,
            "fs mirror period",
            capture_once(shader_path, "fs mirror period", &fs, "select(1.0, 2.0, wrap == {})")[0],
        ),
        image_wrap_mirror,
    );

    let erf2 = wgsl_block(shader_path, &shader_code, "fn", "erf2");
    let erf_caps = capture_once(shader_path, "erf2 poly", &erf2, "var r = 1.0 + ({} + ({} + {} * (a * a)) * a) * a;");
    let (_, erf0) = parse_f32(shader_path, "ERF_POLY[0]", erf_caps[0]);
    let (_, erf1) = parse_f32(shader_path, "ERF_POLY[1]", erf_caps[1]);
    let (_, erf2_c) = parse_f32(shader_path, "ERF_POLY[2]", erf_caps[2]);

    let shadow_fn = wgsl_block(shader_path, &shader_code, "fn", "shadow");
    let s_in = capture_once(shader_path, "shadow inside sigma", &shadow_fn, "abs(p.x) <= half.x - {} * sigma && abs(p.y) <= half.y - corner - {} * sigma");
    assert_eq!(s_in[0], s_in[1]);
    let (_, shadow_inside_sigma_lit) = parse_f32(shader_path, "SHADOW_INSIDE_SIGMA", s_in[0]);
    let s_win = capture_once(shader_path, "shadow window sigma", &shadow_fn, "let start = clamp(-{} * sigma, lo, hi); let end = clamp({} * sigma, lo, hi);");
    assert_eq!(s_win[0], s_win[1]);
    let (_, shadow_window_sigma_lit) = parse_f32(shader_path, "SHADOW_WINDOW_SIGMA", s_win[0]);
    let shadow_div = parse_f32(shader_path, "shadow step div", capture_once(shader_path, "shadow step", &shadow_fn, "let step = (end - start) / {};")[0]).0;
    let shadow_samples = parse_u32(shader_path, "SHADOW_SAMPLES", capture_once(shader_path, "shadow loop", &shadow_fn, "for (var i = 0; i < {}; i = i + 1)")[0]) as usize;
    assert_eq!(shadow_div, shadow_samples as f32, "{shader_path}: shadow step divisor and loop count differ");

    let seg_fn = wgsl_block(shader_path, &shader_code, "fn", "segment");
    let (_, seg_min_len_lit) = parse_f32(shader_path, "SEGMENT_MIN_LEN", capture_once(shader_path, "segment min len", &seg_fn, "if (len < {})")[0]);
    let edge_fn = wgsl_block(shader_path, &shader_code, "fn", "edge");
    let soft_fn = wgsl_block(shader_path, &shader_code, "fn", "soft");
    let (edge_eps, edge_eps_lit) = parse_f32(shader_path, "EDGE_EPSILON", capture_once(shader_path, "edge eps", &edge_fn, "max(length(e), {})")[0]);
    assert_eq!(parse_f32(shader_path, "soft eps", capture_once(shader_path, "soft eps", &soft_fn, "max(dot(e, e), {})")[0]).0, edge_eps);
    let tri_fn = wgsl_block(shader_path, &shader_code, "fn", "triangle");
    let tri_bits = capture_all(&tri_fn, "if ((aa & {}) == {})");
    assert_eq!(tri_bits.len(), 3, "{shader_path}: expected 3 triangle AA bit tests");
    let tri_aa: Vec<u32> = tri_bits.iter().map(|c| {
        let mask = parse_u32(shader_path, "triangle AA mask", c[0]);
        assert_eq!(mask, parse_u32(shader_path, "triangle AA val", c[1]));
        mask
    }).collect();
    let ring_fn = wgsl_block(shader_path, &shader_code, "fn", "ring_arc");
    let (_, quarter_turn_lit) = parse_f32(shader_path, "QUARTER_TURN", capture_once(shader_path, "ring_arc quarter turn", &ring_fn, "let arc = rc * {};")[0]);
    let dash_fn = wgsl_block(shader_path, &shader_code, "fn", "dash_cov");
    let (_, dash_min_total_lit) = parse_f32(shader_path, "DASH_MIN_TOTAL", capture_once(shader_path, "dash_cov min total", &dash_fn, "max(total, {})")[0]);
    let border_fn = wgsl_block(shader_path, &shader_code, "fn", "border_over");
    let (_, opacity_eps_lit) = parse_f32(shader_path, "OPACITY_EPSILON", capture_once(shader_path, "border_over opacity eps", &border_fn, "clamp(opacity, {}, 1.0)")[0]);
    let (_, opaque_hide_lit) = parse_f32(shader_path, "OPAQUE_HIDE_THRESHOLD", capture_once(shader_path, "border_over hide threshold", &border_fn, "shrink && hide > {})")[0]);

    // 3. outline.wgsl
    let outline_path_buf = format!("{}/outline.wgsl", src.dir);
    let outline_path = outline_path_buf.as_str();
    let outline_code = strip_comments(src.outline);
    let outline_hint = parse_decl(outline_path, &outline_code, "const", "OUTLINE_HINT_REACH", "f32");
    let (_, outline_hint_lit) = parse_f32(outline_path, "OUTLINE_HINT_REACH", &outline_hint.raw_value);
    let outline_subpixel_decl = parse_decl(outline_path, &outline_code, "const", "OUTLINE_SUBPIXEL", "bool");
    let outline_subpixel = parse_bool(outline_path, "OUTLINE_SUBPIXEL", &outline_subpixel_decl.raw_value);
    let outline_texel_fn = wgsl_block(outline_path, &outline_code, "fn", "outline_texel");
    let texel_caps = capture_once(outline_path, "outline_texel coords", &outline_texel_fn, "vec2<i32>(i32(i & {}), i32(i >> {}))");
    let tex_mask = parse_u32(outline_path, "outline texel mask", texel_caps[0]);
    let tex_shift = parse_u32(outline_path, "outline texel shift", texel_caps[1]);
    let outline_tex_width = 1u32 << tex_shift;
    assert_eq!(outline_tex_width, tex_mask + 1, "{outline_path}: outline_texel mask/shift mismatch");
    let outline_glyph_fn = wgsl_block(outline_path, &outline_code, "fn", "outline_glyph");
    let across_caps = capture_once(outline_path, "outline_glyph subpixel mask", &outline_glyph_fn, "let across = select(1.0, {}, mode == {});");
    let (outline_stride, outline_stride_lit) = parse_f32(outline_path, "OUTLINE_SUBPIXEL_STRIDE", across_caps[0]);
    let outline_mode_subpixel_mask = parse_u32(outline_path, "OUTLINE_MODE_SUBPIXEL_MASK", across_caps[1]);
    let outline_mode_slug = parse_u32(
        outline_path,
        "OUTLINE_MODE_SLUG",
        capture_once(outline_path, "outline_glyph slug", &outline_glyph_fn, "if (mode == {}) { return outline_slug(")[0],
    );
    let rgb_caps = capture_once(
        outline_path,
        "outline_glyph subpixel rgb/bgr",
        &outline_glyph_fn,
        "if ((mode == {} || mode == {}) && OUTLINE_SUBPIXEL) { return outline_rgb(rec, hint, local, i.radii.z, i.border.z, hw, mode == {}); }",
    );
    let outline_mode_rgb = parse_u32(outline_path, "OUTLINE_MODE_RGB", rgb_caps[0]);
    let outline_mode_bgr = parse_u32(outline_path, "OUTLINE_MODE_BGR", rgb_caps[1]);
    let outline_mode_bgr_arg = parse_u32(outline_path, "OUTLINE_MODE_BGR arg", rgb_caps[2]);
    assert_eq!(outline_mode_bgr, outline_mode_bgr_arg, "{outline_path}: outline_glyph BGR mode check and outline_rgb flag differ");
    let lcd_mask_fn = wgsl_block(outline_path, &outline_code, "fn", "lcd_mask");
    let lcd_stride = parse_u32(outline_path, "lcd_mask stride", capture_once(outline_path, "lcd_mask stride", &lcd_mask_fn, "i32(p.x) * {},")[0]);
    assert_eq!(lcd_stride as f32, outline_stride, "{outline_path}: lcd_mask and outline_glyph subpixel strides differ");

    // 4. layer_blur.wgsl
    let lb_path_buf = format!("{}/layer_blur.wgsl", src.dir);
    let lb_path = lb_path_buf.as_str();
    let lb_code = strip_comments(src.layer_blur);
    let lb_mode_decl = parse_decl(lb_path, &lb_code, "override", "MODE", "u32");
    let lb_mode_blur = parse_u32(lb_path, "LAYER_BLUR_MODE_BLUR", &lb_mode_decl.raw_value);
    let lb_add_decl = parse_decl(lb_path, &lb_code, "override", "ADDITIVE", "bool");
    assert!(!parse_bool(lb_path, "ADDITIVE", &lb_add_decl.raw_value), "{lb_path}: override ADDITIVE must default to false");
    let lb_uniforms = wgsl_block(lb_path, &lb_code, "struct", "Uniforms");
    let lb_taps = parse_u32(lb_path, "LAYER_BLUR_TAPS", capture_once(lb_path, "Uniforms.taps", &lb_uniforms, "taps: array<vec4<f32>, {}>,")[0]) as usize;
    let lb_fs = wgsl_block(lb_path, &lb_code, "fn", "fs");
    let lb_mode_prefilter = parse_u32(lb_path, "LAYER_BLUR_MODE_PREFILTER", capture_once(lb_path, "layer_blur prefilter", &lb_fs, "if (MODE == {}) { let lo =")[0]);
    let lb_mode_reconstruct = parse_u32(
        lb_path,
        "LAYER_BLUR_MODE_RECONSTRUCT",
        capture_once(lb_path, "layer_blur reconstruct", &lb_fs, "if (MODE == {}) { return sample_zero(p.xy * u.mapping.xy); }")[0],
    );

    // 5. backdrop_blur.wgsl
    let bb_path_buf = format!("{}/backdrop_blur.wgsl", src.dir);
    let bb_path = bb_path_buf.as_str();
    let bb_code = strip_comments(src.backdrop_blur);
    let bb_down = wgsl_block(bb_path, &bb_code, "fn", "fs_down");
    let down_caps = capture_once(
        bb_path,
        "fs_down weights",
        &bb_down,
        "return (d + e + i + j) * {} + (a + b + g + f) * {} + (b + c + h + g) * {} + (f + g + l + k) * {} + (g + h + m + l) * {};",
    );
    let (_, bb_down_inner_lit) = parse_f32(bb_path, "BACKDROP_DOWN_INNER_WEIGHT", down_caps[0]);
    assert!(down_caps[1..].iter().all(|&w| w == down_caps[1]), "{bb_path}: fs_down outer quadrant weights differ");
    let (_, bb_down_outer_lit) = parse_f32(bb_path, "BACKDROP_DOWN_OUTER_WEIGHT", down_caps[1]);
    let bb_up = wgsl_block(bb_path, &bb_code, "fn", "fs_up");
    let (_, bb_up_center_lit) = parse_f32(bb_path, "BACKDROP_UP_CENTER_WEIGHT", capture_once(bb_path, "fs_up center", &bb_up, "var c = s(uv) * {};")[0]);
    let (_, bb_up_axial_lit) = parse_f32(bb_path, "BACKDROP_UP_AXIAL_WEIGHT", capture_once(bb_path, "fs_up axial", &bb_up, "s(uv - vec2<f32>(0.0, t.y))) * {};")[0]);
    let (_, bb_up_div_lit) = parse_f32(bb_path, "BACKDROP_UP_DIVISOR", capture_once(bb_path, "fs_up divisor", &bb_up, "c /= {};")[0]);

    // 6. backdrop_composite.wgsl
    let bc_path_buf = format!("{}/backdrop_composite.wgsl", src.dir);
    let bc_path = bc_path_buf.as_str();
    let bc_code = strip_comments(src.backdrop_composite);
    let bc_in = wgsl_block(bc_path, &bc_code, "struct", "In");
    let bc_locs = parse_vertex_locations(bc_path, &bc_in);
    assert_eq!(require_location(bc_path, &bc_locs, "rect"), attr_rect);
    assert_eq!(require_location(bc_path, &bc_locs, "radii"), attr_radii);
    assert_eq!(require_location(bc_path, &bc_locs, "fill"), attr_fill);
    assert_eq!(require_location(bc_path, &bc_locs, "clip"), attr_clip);
    assert_eq!(require_location(bc_path, &bc_locs, "fade"), attr_fade);
    let bc_vs = wgsl_block(bc_path, &bc_code, "fn", "vs");
    let bc_grow_caps = capture_once(
        bc_path,
        "backdrop_composite grow",
        &bc_vs,
        "var lo = i.rect.xy - vec2<f32>({}); var hi = lo + (i.rect.zw + vec2<f32>({}));",
    );
    let (bc_grow, bc_grow_lit) = parse_f32(bc_path, "BACKDROP_COMPOSITE_GROW", bc_grow_caps[0]);
    let (bc_expand, _) = parse_f32(bc_path, "BACKDROP_COMPOSITE_GROW * 2", bc_grow_caps[1]);
    assert_eq!(bc_expand, bc_grow * 2.0, "{bc_path}: vertex grow and size expansion mismatch");

    let mut out = String::with_capacity(4096);
    writeln!(out, "//! Constants and ABI parameters derived from `{}/*.wgsl`.", src.dir).unwrap();
    writeln!(out, "//!").unwrap();
    writeln!(out, "//! Checked in directly so clean builds compile zero WGSL parser code; `shader_consts_tests`").unwrap();
    writeln!(out, "//! parses `{}/*.wgsl` and enforces byte-for-byte parity in `cargo test -p rune-paint --lib`.", src.dir).unwrap();
    writeln!(out).unwrap();
    writeln!(out, "#![forbid(unsafe_code)]").unwrap();
    writeln!(out, "#![allow(").unwrap();
    writeln!(out, "    clippy::excessive_precision,").unwrap();
    writeln!(out, "    reason = \"the checked-in constants keep the digits the WGSL source wrote\"").unwrap();
    writeln!(out, ")]").unwrap();
    writeln!(out).unwrap();
    writeln!(out, "pub const CONTINUOUS_K: f32 = {continuous_k_lit};").unwrap();
    writeln!(out, "pub const CONTINUOUS_PI: f32 = {continuous_pi_lit};").unwrap();
    writeln!(out, "pub const CONTINUOUS_POLY: [f32; 4] = [{cp0}, {cp1}, {cp2}, {cp3}];").unwrap();
    writeln!(out, "pub const CLIP_RADII_MIXED_TAG: u32 = {clip_radii_mixed_tag:#010x};").unwrap();
    writeln!(out, "pub const CLIP_RADII_COARSE_BIT: u32 = {clip_radii_coarse_bit:#010x};").unwrap();
    writeln!(out, "pub const CLIP_RADII_CONTINUOUS_BIT: u32 = {clip_radii_continuous_bit:#010x};").unwrap();
    writeln!(out, "pub const CLIP_RADII_FINE_STEP: f32 = {clip_fine_lit};").unwrap();
    writeln!(out, "pub const CLIP_RADII_COARSE_STEP: f32 = {clip_coarse_lit};").unwrap();
    writeln!(out, "pub const CLIP_RADII_LANE_MASK: u32 = {clip_radii_lane_mask:#x};").unwrap();
    writeln!(out, "pub const CLIP_RADII_LANE_BITS: u32 = {clip_radii_lane_bits};").unwrap();

    writeln!(out, "pub const SHADOW_INSIDE: f32 = {shadow_inside_lit};").unwrap();
    writeln!(out, "pub const PINNED_KIND: f32 = {pinned_kind_lit};").unwrap();
    writeln!(out, "pub const PINNED_KIND_OFF_DECL: &str = {:?};", pinned_kind.line).unwrap();
    writeln!(out, "pub const FS_ENTRY_DECL: &str = {:?};", FS_ENTRY).unwrap();

    writeln!(out, "pub const ATTR_RECT_LOC: u32 = {attr_rect};").unwrap();
    writeln!(out, "pub const ATTR_RADII_LOC: u32 = {attr_radii};").unwrap();
    writeln!(out, "pub const ATTR_FILL_LOC: u32 = {attr_fill};").unwrap();
    writeln!(out, "pub const ATTR_BORDER_LOC: u32 = {attr_border};").unwrap();
    writeln!(out, "pub const ATTR_PARAMS_LOC: u32 = {attr_params};").unwrap();
    writeln!(out, "pub const ATTR_UV_LOC: u32 = {attr_uv};").unwrap();
    writeln!(out, "pub const ATTR_CLIP_LOC: u32 = {attr_clip};").unwrap();
    writeln!(out, "pub const ATTR_FADE_LOC: u32 = {attr_fade};").unwrap();
    writeln!(out, "pub const UBER_ATTR_COUNT: usize = {uber_attr_count};").unwrap();

    writeln!(out, "pub const KIND_RECT_U8: u8 = {kind_rect};").unwrap();
    writeln!(out, "pub const KIND_SHADOW_U8: u8 = {kind_shadow};").unwrap();
    writeln!(out, "pub const KIND_GLYPH_U8: u8 = {kind_glyph};").unwrap();
    writeln!(out, "pub const KIND_INSET_U8: u8 = {kind_inset};").unwrap();
    writeln!(out, "pub const KIND_GRADIENT_U8: u8 = {kind_gradient};").unwrap();
    writeln!(out, "pub const KIND_SEGMENT_U8: u8 = {kind_segment};").unwrap();
    writeln!(out, "pub const KIND_TRIANGLE_U8: u8 = {kind_triangle};").unwrap();
    writeln!(out, "pub const KIND_IMAGE_U8: u8 = {kind_image};").unwrap();
    writeln!(out, "pub const KIND_LAYER_U8: u8 = {kind_layer};").unwrap();
    writeln!(out, "pub const KIND_LAYER_END_U8: u8 = {kind_layer_end};").unwrap();
    writeln!(out, "pub const KIND_DASHED_U8: u8 = {kind_dashed};").unwrap();
    writeln!(out, "pub const KIND_RADIAL_U8: u8 = {kind_radial};").unwrap();
    writeln!(out, "pub const UBER_MAX_KIND_THRESHOLD: f32 = {uber_max_kind_lit};").unwrap();

    writeln!(out, "pub const GROW_RECT_PAD: f32 = {grow_rect_pad_lit};").unwrap();
    writeln!(out, "pub const GROW_RECT_SOFT: f32 = {grow_rect_soft_lit};").unwrap();
    writeln!(out, "pub const GROW_SHADOW_SIGMA: f32 = {grow_shadow_sigma_lit};").unwrap();
    writeln!(out, "pub const GROW_SHADOW_PAD: f32 = {grow_shadow_pad_lit};").unwrap();
    writeln!(out, "pub const GROW_GLYPH: f32 = {grow_glyph_lit};").unwrap();
    writeln!(out, "pub const GROW_FLAT: f32 = {grow_flat_lit};").unwrap();

    writeln!(out, "pub const ERF_POLY: [f32; 3] = [{erf0}, {erf1}, {erf2_c}];").unwrap();
    writeln!(out, "pub const SHADOW_INSIDE_SIGMA: f32 = {shadow_inside_sigma_lit};").unwrap();
    writeln!(out, "pub const SHADOW_WINDOW_SIGMA: f32 = {shadow_window_sigma_lit};").unwrap();
    writeln!(out, "pub const SHADOW_SAMPLES: usize = {shadow_samples};").unwrap();
    writeln!(out, "pub const SHADOW_MIN_SIGMA: f32 = {shadow_min_sigma_lit};").unwrap();

    writeln!(out, "pub const SEGMENT_MIN_LEN: f32 = {seg_min_len_lit};").unwrap();
    writeln!(out, "pub const EDGE_EPSILON: f32 = {edge_eps_lit};").unwrap();
    writeln!(out, "pub const TRIANGLE_AA_AB: u32 = {};", tri_aa[0]).unwrap();
    writeln!(out, "pub const TRIANGLE_AA_BC: u32 = {};", tri_aa[1]).unwrap();
    writeln!(out, "pub const TRIANGLE_AA_CA: u32 = {};", tri_aa[2]).unwrap();
    writeln!(out, "pub const QUARTER_TURN: f32 = {quarter_turn_lit};").unwrap();
    writeln!(out, "pub const DASH_MIN_TOTAL: f32 = {dash_min_total_lit};").unwrap();
    writeln!(out, "pub const SOFT_MIN: f32 = {soft_min_lit};").unwrap();
    writeln!(out, "pub const OPACITY_EPSILON: f32 = {opacity_eps_lit};").unwrap();
    writeln!(out, "pub const OPAQUE_HIDE_THRESHOLD: f32 = {opaque_hide_lit};").unwrap();
    writeln!(out, "pub const LAYER_ADDITIVE_PARAM: f32 = {layer_additive_lit};").unwrap();
    writeln!(out, "pub const INSET_SHARP_SIGMA: f32 = {inset_sharp_lit};").unwrap();
    writeln!(out, "pub const RADIAL_OPEN_THRESHOLD: f32 = {radial_open_thr_lit};").unwrap();
    writeln!(out, "pub const RADIAL_OPEN_OFFSET: f32 = {radial_open_off_lit};").unwrap();
    writeln!(out, "pub const RADIAL_STOP_EPSILON: f32 = {radial_stop_eps_lit};").unwrap();
    writeln!(out, "pub const FLAG_ON_THRESHOLD: f32 = {flag_on_lit};").unwrap();
    writeln!(out, "pub const IMAGE_FLAG_PREMULTIPLIED: u32 = {image_flag_premul};").unwrap();
    writeln!(out, "pub const IMAGE_FLAG_TINT: u32 = {image_flag_tint};").unwrap();
    writeln!(out, "pub const IMAGE_FLAG_NEAREST: u32 = {image_flag_nearest};").unwrap();
    writeln!(out, "pub const IMAGE_FLAG_DISPLAY_P3: u32 = {image_flag_display_p3};").unwrap();
    writeln!(out, "pub const IMAGE_FLAG_LINEAR: u32 = {image_flag_linear};").unwrap();
    writeln!(out, "pub const IMAGE_FLAG_BT2020: u32 = {image_flag_bt2020};").unwrap();
    writeln!(out, "pub const IMAGE_FLAG_INVERT: u32 = {image_flag_invert};").unwrap();
    writeln!(out, "pub const IMAGE_FLAG_OPAQUE: u32 = {image_flag_opaque};").unwrap();
    writeln!(out, "pub const IMAGE_WRAP_EXTEND: u32 = {image_wrap_extend};").unwrap();
    writeln!(out, "pub const IMAGE_WRAP_REPEAT: u32 = {image_wrap_repeat};").unwrap();
    writeln!(out, "pub const IMAGE_WRAP_MIRROR: u32 = {image_wrap_mirror};").unwrap();

    writeln!(out, "pub const OUTLINE_HINT_REACH: f32 = {outline_hint_lit};").unwrap();
    writeln!(out, "pub const OUTLINE_SUBPIXEL: bool = {outline_subpixel};").unwrap();
    writeln!(out, "pub const OUTLINE_SUBPIXEL_OFF_DECL: &str = {:?};", outline_subpixel_decl.line).unwrap();
    writeln!(out, "pub const OUTLINE_TEX_WIDTH: u32 = {outline_tex_width};").unwrap();
    writeln!(out, "pub const OUTLINE_MODE_SLUG: u32 = {outline_mode_slug};").unwrap();
    writeln!(out, "pub const OUTLINE_MODE_RGB: u32 = {outline_mode_rgb};").unwrap();
    writeln!(out, "pub const OUTLINE_MODE_BGR: u32 = {outline_mode_bgr};").unwrap();
    writeln!(out, "pub const OUTLINE_MODE_SUBPIXEL_MASK: u32 = {outline_mode_subpixel_mask};").unwrap();
    writeln!(out, "pub const OUTLINE_SUBPIXEL_STRIDE: f32 = {outline_stride_lit};").unwrap();

    writeln!(out, "pub const LAYER_BLUR_TAPS: usize = {lb_taps};").unwrap();
    writeln!(out, "pub const LAYER_BLUR_OVERRIDE_MODE: &str = \"MODE\";").unwrap();
    writeln!(out, "pub const LAYER_BLUR_OVERRIDE_ADDITIVE: &str = \"ADDITIVE\";").unwrap();
    writeln!(out, "pub const LAYER_BLUR_MODE_BLUR: u32 = {lb_mode_blur};").unwrap();
    writeln!(out, "pub const LAYER_BLUR_MODE_PREFILTER: u32 = {lb_mode_prefilter};").unwrap();
    writeln!(out, "pub const LAYER_BLUR_MODE_RECONSTRUCT: u32 = {lb_mode_reconstruct};").unwrap();

    writeln!(out, "pub const BACKDROP_DOWN_INNER_WEIGHT: f32 = {bb_down_inner_lit};").unwrap();
    writeln!(out, "pub const BACKDROP_DOWN_OUTER_WEIGHT: f32 = {bb_down_outer_lit};").unwrap();
    writeln!(out, "pub const BACKDROP_UP_CENTER_WEIGHT: f32 = {bb_up_center_lit};").unwrap();
    writeln!(out, "pub const BACKDROP_UP_AXIAL_WEIGHT: f32 = {bb_up_axial_lit};").unwrap();
    writeln!(out, "pub const BACKDROP_UP_DIVISOR: f32 = {bb_up_div_lit};").unwrap();
    writeln!(out, "pub const BACKDROP_COMPOSITE_GROW: f32 = {bc_grow_lit};").unwrap();

    out
}
