//! Unit tests for inline SVG `<clipPath>` scratch buffers and cycle/depth guards.

use std::collections::HashSet;
use std::fmt::Write as _;

use rune_core::SmallVec;

use super::super::{Icon, icon_coverage, is_inherited, is_non_rendering};
use super::{ClipDefs, ClipScratch, ClipTarget, Fill, MAX_CLIP_DEPTH, Point, ResolvedClip, Transform, is_empty_mask};

fn px_at(buf: &[u8], side: u32, x: u32, y: u32) -> u8 {
    buf[(y * side + x) as usize]
}

#[test]
fn cycle_detection_depth_cap_and_sibling_reuse_keep_visiting_inline() {
    // Self-cycle terminates without panicking and preserves the entry's own clip shape.
    let self_defs = ClipDefs::parse(
        r#"<defs><clipPath id="a" clip-path="url(#a)"><rect x="0" y="0" width="12" height="24"/></clipPath></defs>"#,
    );
    let self_mask = self_defs
        .resolve_shape_mask("a", Transform::IDENTITY, Point::ZERO, 24, || None)
        .expect("self-cycle mask");
    assert_eq!(px_at(&self_mask, 24, 4, 12), 255);
    assert_eq!(px_at(&self_mask, 24, 18, 12), 0);

    // Mutual 2-cycle intersects both shapes once and stops before revisiting `a`.
    let mutual_defs = ClipDefs::parse(
        r#"<defs>
            <clipPath id="a" clip-path="url(#b)"><rect x="0" y="0" width="16" height="24"/></clipPath>
            <clipPath id="b" clip-path="url(#a)"><rect x="8" y="0" width="16" height="24"/></clipPath>
        </defs>"#,
    );
    let mutual_mask = mutual_defs
        .resolve_shape_mask("a", Transform::IDENTITY, Point::ZERO, 24, || None)
        .expect("mutual-cycle mask");
    assert_eq!(px_at(&mutual_mask, 24, 12, 12), 255);
    assert_eq!(px_at(&mutual_mask, 24, 2, 12), 0);
    assert_eq!(px_at(&mutual_mask, 24, 20, 12), 0);

    // Sibling child shapes referencing the same `clipPath` are not treated as a cycle.
    let sibling_defs = ClipDefs::parse(
        r#"<defs>
            <clipPath id="s"><rect x="0" y="0" width="12" height="24"/></clipPath>
            <clipPath id="u">
                <rect x="0" y="0" width="24" height="12" clip-path="url(#s)"/>
                <rect x="0" y="12" width="24" height="12" clip-path="url(#s)"/>
            </clipPath>
        </defs>"#,
    );
    let sibling_mask = sibling_defs
        .resolve_shape_mask("u", Transform::IDENTITY, Point::ZERO, 24, || None)
        .expect("sibling-reuse mask");
    assert_eq!(px_at(&sibling_mask, 24, 4, 6), 255);
    assert_eq!(px_at(&sibling_mask, 24, 18, 6), 0);
    assert_eq!(px_at(&sibling_mask, 24, 4, 18), 255);
    assert_eq!(px_at(&sibling_mask, 24, 18, 18), 0);

    // A chain longer than `MAX_CLIP_DEPTH` (8) stops after the 8th clip (`c7`, x=14..24),
    // ignores `c8` (x=20..24), and never spills the inline `visiting` buffer.
    let mut chain = String::from("<defs>");
    for i in 0..(MAX_CLIP_DEPTH + 2) {
        let x = if i < MAX_CLIP_DEPTH { i * 2 } else { 20 };
        let w = 24 - x;
        if i + 1 < MAX_CLIP_DEPTH + 2 {
            write!(
                chain,
                r#"<clipPath id="c{i}" clip-path="url(#c{})"><rect x="{x}" y="0" width="{w}" height="24"/></clipPath>"#,
                i + 1,
            )
            .unwrap();
        } else {
            write!(
                chain,
                r#"<clipPath id="c{i}"><rect x="{x}" y="0" width="{w}" height="24"/></clipPath>"#,
            )
            .unwrap();
        }
    }
    chain.push_str("</defs>");
    let chain_defs = ClipDefs::parse(&chain);
    let mut no_bbox = || None;
    let mut visiting: SmallVec<usize, MAX_CLIP_DEPTH> = SmallVec::new();
    let mut paint_buf = Vec::new();
    let mut scratch = ClipScratch::default();
    let ResolvedClip::Mask(chain_mask) = chain_defs.rasterize_def(
        &chain_defs.defs["c0"],
        ClipTarget { ctm: Transform::IDENTITY, origin: Point::ZERO, px: 24 },
        &mut no_bbox,
        &mut visiting,
        &mut paint_buf,
        &mut scratch,
    ) else {
        panic!("expected non-empty chain mask");
    };
    assert!(visiting.is_empty());
    assert!(!visiting.spilled());
    assert_eq!(px_at(&chain_mask.buf, 24, 12, 12), 0);
    assert_eq!(px_at(&chain_mask.buf, 24, 16, 12), 255);
    scratch.recycle_mask(chain_mask, 24);

    // Early return on an `objectBoundingBox` clip with `None` bbox also pops `visiting`.
    let obb_defs = ClipDefs::parse(
        r#"<defs><clipPath id="obb" clipPathUnits="objectBoundingBox"><rect x="0" y="0" width="1" height="1"/></clipPath></defs>"#,
    );
    let obb_res = obb_defs.rasterize_def(
        &obb_defs.defs["obb"],
        ClipTarget { ctm: Transform::IDENTITY, origin: Point::ZERO, px: 8 },
        &mut no_bbox,
        &mut visiting,
        &mut paint_buf,
        &mut scratch,
    );
    assert!(matches!(obb_res, ResolvedClip::Empty));
    assert!(visiting.is_empty());
    assert!(!visiting.spilled());
    let obb_pub = obb_defs
        .resolve_shape_mask("obb", Transform::IDENTITY, Point::ZERO, 8, || None)
        .expect("public obb mask");
    assert_eq!(obb_pub.len(), 64);
    assert!(is_empty_mask(&obb_pub));
}

#[test]
fn rule_stack_spills_past_16_and_restores_inherited_clip_rules() {
    let ring = r#"<path d="M0 0h24v24h-24Z M6 6h12v12h-12Z"/>"#;
    let mut body = String::new();
    // Depth 1: evenodd; depths 2..=16: 15 plain groups (fills the 16-slot inline stack).
    body.push_str(r#"<g clip-rule="evenodd">"#);
    for _ in 0..15 {
        body.push_str("<g>");
    }
    // Depth 17: nonzero (spills `rule_stack` to heap); depth 18: plain; depth 19: evenodd.
    body.push_str(r#"<g clip-rule="nonzero"><g><g clip-rule="evenodd">"#);
    write!(body, r#"<clipPath id="d19">{ring}</clipPath>"#).unwrap();
    body.push_str("</g></g>");
    write!(body, r#"<clipPath id="d17">{ring}</clipPath>"#).unwrap();
    body.push_str("</g>");
    write!(body, r#"<clipPath id="d16">{ring}</clipPath>"#).unwrap();
    for _ in 0..16 {
        body.push_str("</g>");
    }
    write!(body, r#"<clipPath id="d0">{ring}</clipPath>"#).unwrap();

    let defs = ClipDefs::parse(&body);
    assert_eq!(defs.defs["d19"].shapes[0].clip_rule, Fill::EvenOdd);
    assert_eq!(defs.defs["d17"].shapes[0].clip_rule, Fill::NonZero);
    assert_eq!(defs.defs["d16"].shapes[0].clip_rule, Fill::EvenOdd);
    assert_eq!(defs.defs["d0"].shapes[0].clip_rule, Fill::NonZero);

    for (id, center_expected) in [("d19", 0u8), ("d17", 255), ("d16", 0), ("d0", 255)] {
        let mask = defs
            .resolve_shape_mask(id, Transform::IDENTITY, Point::ZERO, 24, || None)
            .expect(id);
        assert_eq!(px_at(&mask, 24, 2, 2), 255, "{id}: outer frame");
        assert_eq!(px_at(&mask, 24, 12, 12), center_expected, "{id}: center");
    }
}

#[test]
fn clip_shapes_stay_inline_up_to_four_and_spill_above_four() {
    let empty_defs = ClipDefs::parse(r#"<defs><clipPath id="empty"/></defs>"#);
    let empty_def = &empty_defs.defs["empty"];
    assert!(empty_def.shapes.is_empty());
    assert!(!empty_def.shapes.spilled());
    let empty_mask = empty_defs
        .resolve_shape_mask("empty", Transform::IDENTITY, Point::ZERO, 16, || None)
        .expect("empty mask");
    assert!(is_empty_mask(&empty_mask));

    for count in 1..=8usize {
        let mut body = String::from(r#"<defs><clipPath id="s">"#);
        for i in 0..count {
            write!(body, r#"<rect x="{}" y="0" width="2" height="32"/>"#, i * 4).unwrap();
        }
        body.push_str("</clipPath></defs>");

        let defs = ClipDefs::parse(&body);
        let def = &defs.defs["s"];
        assert_eq!(def.shapes.len(), count);
        assert_eq!(def.shapes.spilled(), count > 4, "count={count}");

        let mask = defs
            .resolve_shape_mask("s", Transform::IDENTITY, Point::ZERO, 32, || None)
            .expect("strip mask");
        for i in 0..8usize {
            let strip_expected = if i < count { 255 } else { 0 };
            assert_eq!(px_at(&mask, 32, (i * 4 + 1) as u32, 16), strip_expected, "count={count} i={i}");
            assert_eq!(px_at(&mask, 32, (i * 4 + 2) as u32, 16), 0, "gap count={count} i={i}");
        }
    }
}

#[test]
fn clip_scratch_reuses_mask_and_paint_buffers_without_residue() {
    let defs = ClipDefs::parse(
        r#"<defs>
            <clipPath id="left"><rect x="0" y="0" width="12" height="24"/></clipPath>
            <clipPath id="top"><rect x="0" y="0" width="24" height="12"/></clipPath>
            <clipPath id="chained" clip-path="url(#top)"><rect x="0" y="0" width="12" height="24"/></clipPath>
            <clipPath id="disjoint" clip-path="url(#top)"><rect x="0" y="16" width="12" height="8"/></clipPath>
            <clipPath id="c2"><circle cx="10" cy="10" r="3"/></clipPath>
            <clipPath id="disjoint_circles" clip-path="url(#c2)"><circle cx="4" cy="4" r="3"/></clipPath>
            <clipPath id="path_clip"><path d="M0 0h6v6h-6Z"/></clipPath>
            <clipPath id="empty"/>
            <clipPath id="degen"><line x1="0" y1="0" x2="24" y2="24"/></clipPath>
            <clipPath id="off"><rect x="100" y="100" width="8" height="8"/></clipPath>
            <clipPath id="child">
                <rect x="4" y="4" width="16" height="16" clip-path="url(#left)"/>
                <rect x="14" y="14" width="8" height="8" clip-path="url(#left)"/>
            </clipPath>
        </defs>"#,
    );
    let px = 24u32;
    let stride = px as usize;
    let target = ClipTarget { ctm: Transform::IDENTITY, origin: Point::ZERO, px };
    let mut paint_buf = vec![0xA5u8; stride * stride];
    let paint_snap = (paint_buf.as_ptr().addr(), paint_buf.capacity());
    let mut scratch = ClipScratch::default();

    assert!(matches!(defs.resolve_shape_mask_with("missing", target, &mut paint_buf, &mut scratch, || None), ResolvedClip::Unclipped));
    assert!(defs.resolve_shape_mask("missing", Transform::IDENTITY, Point::ZERO, px, || None).is_none());
    assert!(matches!(defs.resolve_shape_mask_with("empty", target, &mut paint_buf, &mut scratch, || None), ResolvedClip::Empty));
    assert!(matches!(defs.resolve_shape_mask_with("degen", target, &mut paint_buf, &mut scratch, || None), ResolvedClip::Empty));
    assert!(scratch.pool.is_empty(), "empty/degenerate clips must not allocate masks");

    // Warm up the pool to its peak depth (mask + shape_buf + child_mask).
    for id in ["chained", "child"] {
        let ResolvedClip::Mask(m) = defs.resolve_shape_mask_with(id, target, &mut paint_buf, &mut scratch, || None) else {
            panic!("expected non-empty warmup mask for {id}");
        };
        scratch.recycle_mask(m, stride);
    }
    let peak_pool = scratch.pool.len();
    assert!(peak_pool <= 3, "unexpected pool depth {peak_pool}");
    let seen_ptrs: HashSet<usize> = scratch.pool.iter().map(|e| e.buf.as_ptr().addr()).collect();

    for (id, expect_non_empty) in [
        ("left", true),
        ("top", true),
        ("chained", true),
        ("path_clip", true),
        ("child", true),
        ("disjoint", false),
        ("disjoint_circles", false),
        ("off", false),
    ] {
        let expected = defs
            .resolve_shape_mask(id, Transform::IDENTITY, Point::ZERO, px, || None)
            .expect(id);
        match defs.resolve_shape_mask_with(id, target, &mut paint_buf, &mut scratch, || None) {
            ResolvedClip::Mask(m) => {
                assert!(expect_non_empty, "{id} should be empty");
                assert_eq!(m.buf, expected, "{id} mask bytes diverged");
                assert!(seen_ptrs.contains(&m.buf.as_ptr().addr()), "{id} allocated a new mask");
                let [x0, y0, x1, y1] = m.dirty;
                for y in 0..px {
                    for x in 0..px {
                        if x < x0 || x >= x1 || y < y0 || y >= y1 {
                            assert_eq!(px_at(&m.buf, px, x, y), 0, "{id} non-zero outside dirty rect at ({x},{y})");
                        }
                    }
                }
                scratch.recycle_mask(m, stride);
            }
            ResolvedClip::Empty => {
                assert!(!expect_non_empty, "{id} should be non-empty");
                assert_eq!(expected.len(), stride * stride, "{id} public empty mask len");
                assert!(is_empty_mask(&expected), "{id} public mask must be all zeroes");
            }
            ResolvedClip::Unclipped => panic!("{id} must resolve"),
        }
        assert_eq!((paint_buf.as_ptr().addr(), paint_buf.capacity()), paint_snap, "{id} reallocated paint_buf");
        assert_eq!(scratch.pool.len(), peak_pool, "{id} leaked or grew mask pool");
    }

    // Shrinking and growing a recycled mask clears both the recorded dirty rect and the grown tail.
    let mut small = scratch.take_zeroed(8 * 8);
    assert!(small.iter().all(|&b| b == 0));
    small.fill(0xFF);
    scratch.recycle(small, 8, Some([0, 0, 8, 8]));
    let grown = scratch.take_zeroed(stride * stride);
    assert_eq!(grown.len(), stride * stride);
    assert!(grown.iter().all(|&b| b == 0));
}

#[test]
fn non_rendering_inherited_and_clipped_icon_layers_match_expected() {
    for tag in [
        "defs", "clipPath", "mask", "symbol", "linearGradient", "radialGradient", "pattern", "marker",
        "filter", "title", "desc", "metadata", "style", "script", "foreignObject",
    ] {
        assert!(is_non_rendering(tag), "{tag} must be non-rendering");
    }
    for tag in ["", "g", "a", "svg", "path", "rect", "circle", "DEFS", "clippath"] {
        assert!(!is_non_rendering(tag), "{tag} must render");
    }
    for attr in [
        "fill", "stroke", "stroke-width", "stroke-linecap", "stroke-linejoin", "stroke-miterlimit",
        "fill-rule", "fill-opacity", "stroke-opacity", "stroke-dasharray", "stroke-dashoffset",
    ] {
        assert!(is_inherited(attr), "{attr} must be inherited");
    }
    for attr in ["", "opacity", "transform", "clip-path", "display", "FILL", "id"] {
        assert!(!is_inherited(attr), "{attr} must not be inherited");
    }

    let icon = Icon {
        name: "clip-layers",
        view: 24.0,
        body: r#"<defs>
            <clipPath id="l"><rect x="0" y="0" width="12" height="24"/></clipPath>
            <clipPath id="r"><rect x="12" y="0" width="12" height="24"/></clipPath>
            <clipPath id="t"><rect x="0" y="0" width="24" height="12"/></clipPath>
            <clipPath id="obb" clipPathUnits="objectBoundingBox"><circle cx="0.5" cy="0.5" r="0.5"/></clipPath>
        </defs>
        <g clip-path="url(#l)"><g clip-path="url(#t)"><rect x="0" y="0" width="24" height="24" fill="currentColor"/></g></g>
        <g clip-path="url(#l)"><rect x="20" y="0" width="4" height="4" fill="currentColor"/></g>
        <g clip-path="url(#r)" opacity="0.5"><rect x="14" y="14" width="8" height="8" fill="currentColor"/></g>
        <rect x="2" y="14" width="8" height="8" fill="currentColor" stroke="currentColor" stroke-width="4" clip-path="url(#obb)"/>"#,
    };
    let cov = icon_coverage(&icon, 24);
    assert_eq!(px_at(&cov, 24, 4, 4), 255);
    assert_eq!(px_at(&cov, 24, 18, 4), 0);
    assert_eq!(px_at(&cov, 24, 22, 2), 0);
    assert_eq!(px_at(&cov, 24, 13, 13), 0);
    assert_eq!(px_at(&cov, 24, 18, 18), 128);
    assert_eq!(px_at(&cov, 24, 6, 18), 255);
    assert_eq!(px_at(&cov, 24, 1, 13), 0);
    assert_eq!(px_at(&cov, 24, 11, 18), 0);
}

#[test]
fn clip_path_dag_hits_total_work_budget() {
    // 8-level DAG with fanout 16 would evaluate 16^7 = 268M masks without MAX_CLIP_OPS.
    let mut svg = String::from("<defs>");
    for level in 0..7 {
        write!(svg, r#"<clipPath id="c{level}">"#).unwrap();
        for _ in 0..16 {
            write!(
                svg,
                r#"<rect x="0" y="0" width="16" height="16" clip-path="url(#c{})"/>"#,
                level + 1
            )
            .unwrap();
        }
        svg.push_str("</clipPath>");
    }
    svg.push_str(r#"<clipPath id="c7"><rect x="0" y="0" width="16" height="16"/></clipPath></defs>"#);

    let defs = ClipDefs::parse(&svg);
    let mut paint_buf = Vec::new();
    let mut scratch = ClipScratch::default();
    let target = ClipTarget { ctm: Transform::IDENTITY, origin: Point::ZERO, px: 16 };
    let res = defs.resolve_shape_mask_with("c0", target, &mut paint_buf, &mut scratch, || None);
    assert!(matches!(res, ResolvedClip::Empty));
    assert_eq!(scratch.ops, super::MAX_CLIP_OPS);
}
