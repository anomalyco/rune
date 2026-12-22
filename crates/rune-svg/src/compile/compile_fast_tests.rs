//! Correctness and TLS lifecycle tests for pooled SVG compilation (`SvgCompileScratch`).

use std::cell::Cell;

use rune_core::rest_hooks::{hash_usable_cap, run_thread_rest_hooks, run_thread_trim_hooks};

use crate::geom::Transform;
use crate::limits::{CompileBudget, SvgOptions};
use crate::path_stroke::PathBuf;
use crate::xml::{ViewBox, XmlDoc};

use super::defs::{GradientDef, GradientStop};
use super::resources::OwnedDoc;
use super::scratch::{
    COMPILE_HOOKS_REGISTERED, COMPILE_REST_EPOCH, COMPILE_SCRATCH, MAX_SPARE_DOCS, STEADY_CAPS,
    ScratchCaps, SvgCompileScratch, SvgCompileScratchGuard, TRIM_CAPS, compile_doc,
};
use super::walk::CmdSink;
use super::{ClipPlan, CompiledSvg, DrawCmd, FilterPrimKind, MaskPlan, Paint, compile_icon_plan, compile_svg};

const SUB_SVG_URI: &str = "data:image/svg+xml,%3Csvg%20xmlns%3D%22http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg%22%20width%3D%228%22%20height%3D%228%22%3E%3Cdefs%3E%3Crect%20id%3D%22sr%22%20width%3D%224%22%20height%3D%224%22%20fill%3D%22red%22%2F%3E%3C%2Fdefs%3E%3Cuse%20href%3D%22%23sr%22%2F%3E%3C%2Fsvg%3E";
const SUB_SVG_SMALL: &str = "data:image/svg+xml,%3Csvg%20xmlns%3D%22http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg%22%20width%3D%224%22%20height%3D%224%22%3E%3Crect%20width%3D%222%22%20height%3D%222%22%20fill%3D%22blue%22%2F%3E%3C%2Fsvg%3E";
const SUB_SVG_BAD: &str = "data:image/svg+xml,%3Csvg%3E%3Crect%3E%3C%2Fsvg%3E";
const VB16: ViewBox = ViewBox { x: 0.0, y: 0.0, w: 16.0, h: 16.0 };

fn arr_eq<const N: usize>(a: [f32; N], b: [f32; N]) -> bool {
    a.into_iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
}
fn opt_arr_eq<const N: usize>(a: Option<[f32; N]>, b: Option<[f32; N]>) -> bool {
    match (a, b) { (Some(x), Some(y)) => arr_eq(x, y), (None, None) => true, _ => false }
}
fn tf_eq(a: Transform, b: Transform) -> bool {
    arr_eq([a.xx, a.xy, a.yx, a.yy, a.x, a.y], [b.xx, b.xy, b.yx, b.yy, b.x, b.y])
}
fn path_eq(a: &PathBuf, b: &PathBuf) -> bool {
    let (ab, bb) = (a.bounds(), b.bounds());
    a.verbs == b.verbs
        && a.points.len() == b.points.len()
        && a.points.iter().zip(&b.points).all(|(p, q)| p.x.to_bits() == q.x.to_bits() && p.y.to_bits() == q.y.to_bits())
        && a.weights.len() == b.weights.len()
        && a.weights.iter().zip(&b.weights).all(|(x, y)| x.to_bits() == y.to_bits())
        && arr_eq([ab.left(), ab.top(), ab.right(), ab.bottom()], [bb.left(), bb.top(), bb.right(), bb.bottom()])
}
fn stops_eq(a: &[GradientStop], b: &[GradientStop]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| {
        x.offset.to_bits() == y.offset.to_bits() && x.color == y.color
            && x.is_current_color == y.is_current_color && x.stop_opacity.to_bits() == y.stop_opacity.to_bits()
    })
}
fn assert_paint_eq(a: &Paint, b: &Paint) {
    assert_eq!(format!("{a:?}"), format!("{b:?}"));
    match (a, b) {
        (Paint::Gradient(GradientDef::Linear(x)), Paint::Gradient(GradientDef::Linear(y))) => {
            assert!(tf_eq(x.transform, y.transform) && stops_eq(&x.stops, &y.stops));
        }
        (Paint::Gradient(GradientDef::Radial(x)), Paint::Gradient(GradientDef::Radial(y))) => {
            assert!(tf_eq(x.transform, y.transform) && stops_eq(&x.stops, &y.stops));
        }
        (Paint::Pattern(x), Paint::Pattern(y)) => {
            assert!(arr_eq(x.tile_rect, y.tile_rect) && tf_eq(x.pattern_tf, y.pattern_tf));
            assert_cmds_bit_eq(&x.cmds, &y.cmds);
        }
        _ => {}
    }
}
fn assert_clip_eq(a: &ClipPlan, b: &ClipPlan) {
    assert!(tf_eq(a.clip_tf, b.clip_tf) && tf_eq(a.owner_ctm, b.owner_ctm) && opt_arr_eq(a.owner_bbox, b.owner_bbox));
    assert_eq!(a.shapes.len(), b.shapes.len());
    for (x, y) in a.shapes.iter().zip(&b.shapes) {
        assert!(path_eq(&x.path, &y.path) && tf_eq(x.ctm, y.ctm) && x.rule == y.rule);
        if let (Some(cx), Some(cy)) = (&x.child_clip, &y.child_clip) { assert_clip_eq(cx, cy); }
    }
    if let (Some(px), Some(py)) = (&a.parent_clip, &b.parent_clip) { assert_clip_eq(px, py); }
}
fn assert_mask_eq(a: &MaskPlan, b: &MaskPlan) {
    assert!(opt_arr_eq(a.rect_user, b.rect_user) && tf_eq(a.owner_ctm, b.owner_ctm));
    assert_cmds_bit_eq(&a.cmds, &b.cmds);
    if let (Some(px), Some(py)) = (&a.parent_mask, &b.parent_mask) { assert_mask_eq(px, py); }
}
fn assert_cmds_bit_eq(a: &[DrawCmd], b: &[DrawCmd]) {
    assert_eq!(a.len(), b.len());
    for (x, y) in a.iter().zip(b) {
        match (x, y) {
            (
                DrawCmd::PushLayer { opacity: o1, blend_mode: bm1, rect_clip: rc1, clip: c1, mask: m1, filter: f1, layer_bbox_root: b1 },
                DrawCmd::PushLayer { opacity: o2, blend_mode: bm2, rect_clip: rc2, clip: c2, mask: m2, filter: f2, layer_bbox_root: b2 },
            ) => {
                assert!(o1.to_bits() == o2.to_bits() && bm1 == bm2 && opt_arr_eq(*b1, *b2));
                if let (Some((r1, t1)), Some((r2, t2))) = (rc1, rc2) { assert!(arr_eq(*r1, *r2) && tf_eq(*t1, *t2)); }
                if let (Some(cx), Some(cy)) = (c1, c2) { assert_clip_eq(cx, cy); }
                if let (Some(mx), Some(my)) = (m1, m2) { assert_mask_eq(mx, my); }
                if let (Some(fx), Some(fy)) = (f1, f2) {
                    assert!(tf_eq(fx.owner_ctm, fy.owner_ctm) && opt_arr_eq(fx.region_user, fy.region_user));
                    for (px, py) in fx.prims.iter().zip(&fy.prims) {
                        if let (FilterPrimKind::Image { pixmap: p1, cmds: ic1 }, FilterPrimKind::Image { pixmap: p2, cmds: ic2 }) = (&px.kind, &py.kind) {
                            assert_eq!(p1, p2);
                            assert_cmds_bit_eq(ic1, ic2);
                        }
                    }
                }
            }
            (DrawCmd::PopLayer, DrawCmd::PopLayer) => {}
            (
                DrawCmd::DrawPath { path: p1, ctm: t1, fill: f1, stroke: s1, stroke_first: sf1, crisp_edges: ce1, object_bbox: ob1 },
                DrawCmd::DrawPath { path: p2, ctm: t2, fill: f2, stroke: s2, stroke_first: sf2, crisp_edges: ce2, object_bbox: ob2 },
            ) => {
                assert!(path_eq(p1, p2) && tf_eq(*t1, *t2) && sf1 == sf2 && ce1 == ce2 && arr_eq(*ob1, *ob2));
                if let (Some(fx), Some(fy)) = (f1, f2) {
                    assert!(fx.opacity.to_bits() == fy.opacity.to_bits() && fx.rule == fy.rule);
                    assert_paint_eq(&fx.paint, &fy.paint);
                }
                if let (Some(sx), Some(sy)) = (s1, s2) {
                    assert!(sx.opacity.to_bits() == sy.opacity.to_bits() && sx.width.to_bits() == sy.width.to_bits());
                    assert!(sx.miter_limit.to_bits() == sy.miter_limit.to_bits() && sx.dashoffset.to_bits() == sy.dashoffset.to_bits());
                    assert_eq!(sx.dasharray.len(), sy.dasharray.len());
                    assert!(sx.dasharray.iter().zip(&sy.dasharray).all(|(u, v)| u.to_bits() == v.to_bits()));
                    assert_paint_eq(&sx.paint, &sy.paint);
                }
            }
            (
                DrawCmd::DrawImage { pixmap: p1, dst_rect: d1, ctm: t1, opacity: o1, par: par1 },
                DrawCmd::DrawImage { pixmap: p2, dst_rect: d2, ctm: t2, opacity: o2, par: par2 },
            ) => assert!(p1 == p2 && arr_eq(*d1, *d2) && tf_eq(*t1, *t2) && o1.to_bits() == o2.to_bits() && par1 == par2),
            _ => panic!("DrawCmd variant mismatch"),
        }
    }
}
fn assert_compiled_bit_eq(a: &CompiledSvg, b: &CompiledSvg) {
    assert_eq!(format!("{a:?}"), format!("{b:?}"));
    assert!(arr_eq(a.intrinsic, b.intrinsic) && arr_eq(a.viewport_size, b.viewport_size) && tf_eq(a.root_vb_tf, b.root_vb_tf));
    assert_eq!(a.default_current_color, b.default_current_color);
    assert_eq!(a.default_stroke_scale.to_bits(), b.default_stroke_scale.to_bits());
    assert_cmds_bit_eq(&a.cmds, &b.cmds);
}

fn assert_scratch_clean(s: &SvgCompileScratch) {
    let (glen, _, gdepth) = s.guard.test_state();
    assert!(s.docs.is_empty() && s.sinks.is_empty() && s.tasks.is_empty());
    assert!(s.ancestors.is_empty() && s.use_cycle.is_empty() && glen == 0 && gdepth == 0);
    assert!(s.xml.test_is_empty() && s.css_scratch.test_is_empty() && s.spare_docs.len() <= MAX_SPARE_DOCS);
    assert!(s.spare_docs.iter().all(|d| d.doc.test_is_empty() && d.defs.test_is_empty() && d.sheet.rules.is_empty()));
    assert!(s.spare_sinks.iter().all(|k| k.cmds.is_empty() && k.layer_stack.is_empty()));
    assert!(s.spare_id_keys.iter().all(String::is_empty));
}

fn assert_scratch_capped(s: &SvgCompileScratch, caps: ScratchCaps) {
    assert_scratch_clean(s);
    let map_lim = hash_usable_cap(caps.max_map_entries);
    assert!(s.spare_docs.len() <= caps.max_spare_docs && s.spare_docs.capacity() <= caps.max_spare_docs);
    for d in &s.spare_docs {
        let (src, unesc, attrs, nodes) = d.doc.test_caps();
        let (ids, stops) = d.defs.test_caps();
        assert!(src <= caps.max_bytes && unesc <= caps.max_bytes && attrs <= caps.max_entries && nodes <= caps.max_entries);
        assert!(ids <= map_lim && stops <= map_lim);
    }
    assert!(s.spare_sinks.len() <= caps.max_spare_sinks && s.spare_sinks.capacity() <= caps.max_spare_sinks);
    assert!(s.spare_sinks.iter().all(|k| k.cmds.capacity() <= caps.max_entries && k.layer_stack.capacity() <= caps.max_entries));
    assert!(s.spare_id_keys.len() <= caps.max_spare_id_keys && s.spare_id_keys.capacity() <= caps.max_spare_id_keys);
    assert!(s.spare_id_keys.iter().all(|k| k.capacity() > 0 && k.capacity() <= caps.max_id_key_bytes));
    assert!(s.docs.capacity() <= caps.max_spare_docs + 1 && s.sinks.capacity() <= caps.max_spare_sinks + 1);
    assert!(s.guard.test_state().1 <= caps.max_entries && s.tasks.capacity() <= caps.max_entries);
    assert!(s.ancestors.capacity() <= caps.max_entries && s.use_cycle.capacity() <= caps.max_entries);
    let (xf, xre, xrd, xs, xn) = s.xml.test_caps();
    assert!(xf <= caps.max_entries && xre <= caps.max_entries && xrd <= caps.max_bytes && xs <= caps.max_entries && xn <= caps.max_entries);
    let (co, cm, cc) = s.css_scratch.test_caps();
    assert!(co <= caps.max_bytes && cm <= caps.max_entries && cc <= caps.max_entries);
}

#[test]
fn pooled_matches_fresh_across_features_and_errors() {
    run_thread_rest_hooks();
    let sub_scene = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><image x="1" y="2" width="10" height="10" href="{SUB_SVG_URI}"/><image x="0" y="0" width="0" height="0" href="{SUB_SVG_SMALL}"/></svg>"##
    );
    let fixtures: Vec<&str> = vec![
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><path d="M2 2L22 12L2 22Z" fill="currentColor" stroke="#123456" stroke-width="2" stroke-dasharray="3 1"/></svg>"##,
        r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="40" height="40"><defs><linearGradient id="base"><stop offset="0%" stop-color="#f00"/><stop offset="50%" stop-color="currentColor" stop-opacity="0.5"/><stop offset="100%" stop-color="#00f"/></linearGradient><linearGradient id="g1" href="#base" x2="0%" y2="100%"/><radialGradient id="g2" xlink:href="#base"/></defs><rect width="20" height="40" fill="url(#g1)"/><rect x="20" width="20" height="40" fill="url(#g2)"/></svg>"##,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><defs><clipPath id="c0"><rect width="20" height="20"/></clipPath><clipPath id="c1" clip-path="url(#c0)"><circle cx="10" cy="10" r="10"/></clipPath><mask id="m1"><rect width="32" height="32" fill="#fff"/></mask><pattern id="p1" width="4" height="4" patternUnits="userSpaceOnUse"><rect width="2" height="2" fill="#0f0"/></pattern><rect id="box" width="8" height="8" fill="#f0f"/><filter id="f1"><feImage href="#box"/></filter></defs><g clip-path="url(#c1)" mask="url(#m1)" filter="url(#f1)" opacity="0.8"><rect width="32" height="32" fill="url(#p1)"/><use href="#box" x="4" y="4"/></g></svg>"##,
        r##"<!DOCTYPE svg [<!ENTITY box '<rect width="5" height="5" fill="#112233"/>'>]><svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" data-note="a&amp;b"><style>.a { fill: #abcdef; }</style>&box;<rect class="a" style="/*c*/stroke:#334455;stroke-width:1" width="6" height="6"/></svg>"##,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><defs><rect id=" dup " width="2" height="2" fill="#f00"/><rect id="dup" width="6" height="6" fill="#0f0"/></defs><use href="#dup"/></svg>"##,
        &sub_scene,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10" display="none"><rect width="10" height="10" fill="#f00"/></svg>"##,
    ];
    let bad_svgs = [
        r##"<svg><rect></svg>"##.to_owned(),
        r##"<svg><g>"##.to_owned(),
        r##"<not-svg width="10" height="10"/>"##.to_owned(),
        format!(r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><image width="5" height="5" href="{SUB_SVG_BAD}"/></svg>"##),
    ];
    let opts = SvgOptions { current_color: [10, 20, 30, 255], ..SvgOptions::default() };
    let mut warm = SvgCompileScratch::default();
    for svg in &fixtures {
        let fresh = compile_doc(svg, None, &opts, &mut opts.budget.clone(), &mut SvgCompileScratch::default()).expect("fresh");
        let pooled = compile_doc(svg, None, &opts, &mut opts.budget.clone(), &mut warm).expect("pooled");
        assert_compiled_bit_eq(&fresh, &pooled);
        assert_scratch_clean(&warm);
        assert_compiled_bit_eq(&fresh, &compile_svg(svg.as_bytes(), &opts).expect("public"));
    }
    for bad in &bad_svgs {
        assert!(compile_doc(bad, None, &opts, &mut opts.budget.clone(), &mut warm).is_err());
        assert_scratch_clean(&warm);
    }
    let mut tight = CompileBudget { max_nodes: 1, ..opts.budget.clone() };
    assert!(compile_doc(fixtures[0], None, &opts, &mut tight, &mut warm).is_err());
    assert_scratch_clean(&warm);
    let mut tight_depth = CompileBudget { max_xml_depth: 0, ..opts.budget.clone() };
    assert!(compile_doc(r##"<svg><g><rect width="1" height="1"/></g></svg>"##, None, &opts, &mut tight_depth, &mut warm).is_err());
    assert_scratch_clean(&warm);
    assert_compiled_bit_eq(
        &compile_doc(fixtures[2], None, &opts, &mut opts.budget.clone(), &mut SvgCompileScratch::default()).expect("fresh2"),
        &compile_doc(fixtures[2], None, &opts, &mut opts.budget.clone(), &mut warm).expect("pooled2"),
    );
    let frag = r##"<path d="M0 0L16 16" stroke="#ff00aa" stroke-width="2"/>"##;
    assert!(XmlDoc::parse_fragment(frag, &mut CompileBudget::root()).is_ok());
    let f_fresh = compile_doc(frag, Some(VB16), &opts, &mut opts.budget.clone(), &mut SvgCompileScratch::default()).expect("ff");
    assert_compiled_bit_eq(&f_fresh, &compile_doc(frag, Some(VB16), &opts, &mut opts.budget.clone(), &mut warm).expect("fw"));
    assert_compiled_bit_eq(&f_fresh, &CompiledSvg::from_fragment(frag, [0.0, 0.0, 16.0, 16.0], &opts).expect("fp"));
    let plan = compile_icon_plan(frag, [0.0, 0.0, 16.0, 16.0], 16, opts.current_color, 1.0).expect("plan");
    assert_eq!(plan.px(), 16);
    assert!(COMPILE_SCRATCH.with(|c| c.borrow().is_some()));
    run_thread_rest_hooks();
}

#[test]
fn warm_pointer_key_and_spare_doc_reuse() {
    run_thread_rest_hooks();
    let opts = SvgOptions::default();
    let mut scratch = SvgCompileScratch::default();
    let big = format!(r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><rect x="0" y="0" width="4" height="4" fill="#111"/><rect x="4" y="0" width="4" height="4" fill="#222"/><image width="8" height="8" href="{SUB_SVG_URI}"/></svg>"##);
    let small = format!(r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><rect width="2" height="2" fill="#333"/><image width="4" height="4" href="{SUB_SVG_SMALL}"/></svg>"##);
    compile_doc(&big, None, &opts, &mut opts.budget.clone(), &mut scratch).expect("big");
    let root_ptrs = scratch.spare_docs.last().expect("root").doc.test_ptrs();
    let (sub_ptr, tasks_ptr) = (scratch.spare_docs[0].doc.test_ptrs().0, scratch.tasks.as_ptr());
    compile_doc(&small, None, &opts, &mut opts.budget.clone(), &mut scratch).expect("small");
    assert_eq!(scratch.spare_docs.last().expect("root2").doc.test_ptrs(), root_ptrs);
    assert_eq!(scratch.spare_docs[0].doc.test_ptrs().0, sub_ptr);
    assert_eq!(scratch.tasks.as_ptr(), tasks_ptr);

    let mut ks = SvgCompileScratch::default();
    let id1 = r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect id="alpha_key_1234" width="4" height="4"/></svg>"##;
    let id2 = r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect id="beta_key" width="4" height="4"/><rect id="beta_key" width="2" height="2"/></svg>"##;
    compile_doc(id1, None, &opts, &mut opts.budget.clone(), &mut ks).expect("id1");
    assert_eq!(ks.spare_id_keys.len(), 1);
    let key_ptr = ks.spare_id_keys[0].as_ptr();
    compile_doc(id2, None, &opts, &mut opts.budget.clone(), &mut ks).expect("id2");
    assert_eq!((ks.spare_id_keys.len(), ks.spare_id_keys[0].as_ptr()), (1, key_ptr));

    let img_tag = format!("<image width=\"8\" height=\"8\" href=\"{SUB_SVG_SMALL}\"/>");
    let many = format!(r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">{}</svg>"##, img_tag.repeat(6));
    compile_doc(&many, None, &opts, &mut CompileBudget::root(), &mut scratch).expect("many");
    assert_eq!(scratch.spare_docs.len(), MAX_SPARE_DOCS);
}

#[test]
fn tls_caps_trim_rest_and_single_hook_registration() {
    run_thread_rest_hooks();
    {
        let mut g = SvgCompileScratchGuard::checkout();
        assert!(COMPILE_HOOKS_REGISTERED.with(Cell::get));
        for _ in 0..6 {
            let mut d = OwnedDoc::default();
            d.doc.test_reserve(STEADY_CAPS.max_bytes * 2, STEADY_CAPS.max_bytes * 2, STEADY_CAPS.max_entries * 2, STEADY_CAPS.max_entries * 2);
            d.defs.test_reserve(STEADY_CAPS.max_map_entries * 4, STEADY_CAPS.max_map_entries * 4);
            g.scratch.spare_docs.push(d);
            let mut s = CmdSink::new();
            s.layer_stack.reserve(STEADY_CAPS.max_entries * 2);
            g.scratch.spare_sinks.push(s);
        }
        for _ in 0..(STEADY_CAPS.max_spare_id_keys + 40) {
            g.scratch.spare_id_keys.push(String::with_capacity(STEADY_CAPS.max_id_key_bytes * 4));
        }
        // Keep one small key at the tail so the slot stays parked even if an allocator drops oversized buffers.
        g.scratch.spare_id_keys.push(String::with_capacity(16));
        g.scratch.guard.test_reserve(STEADY_CAPS.max_entries * 2);
        g.scratch.tasks.reserve(STEADY_CAPS.max_entries * 2);
        g.scratch.ancestors.reserve(STEADY_CAPS.max_entries * 2);
        g.scratch.use_cycle.reserve(STEADY_CAPS.max_entries * 2);
        g.scratch.xml.test_reserve(STEADY_CAPS.max_bytes * 2, STEADY_CAPS.max_entries * 2);
        g.scratch.css_scratch.test_reserve(STEADY_CAPS.max_bytes * 2, STEADY_CAPS.max_entries * 2);
    }
    COMPILE_SCRATCH.with(|c| assert_scratch_capped(c.borrow().as_ref().expect("parked"), STEADY_CAPS));

    let e0 = COMPILE_REST_EPOCH.with(Cell::get);
    run_thread_trim_hooks();
    assert_eq!(COMPILE_REST_EPOCH.with(Cell::get), e0.wrapping_add(1));
    COMPILE_SCRATCH.with(|c| assert_scratch_capped(c.borrow().as_ref().expect("trimmed"), TRIM_CAPS));

    run_thread_rest_hooks();
    assert!(COMPILE_SCRATCH.with(|c| c.borrow().is_none()));
    let small_ptr = {
        let mut g = SvgCompileScratchGuard::checkout();
        let mut d = OwnedDoc::default();
        d.doc.test_reserve(64, 0, 8, 8);
        let p = d.doc.test_ptrs().0;
        g.scratch.spare_docs.push(d);
        p
    };
    run_thread_trim_hooks();
    COMPILE_SCRATCH.with(|c| {
        let slot = c.borrow();
        let parked = slot.as_ref().expect("small retained");
        assert_eq!(parked.spare_docs.len(), 1);
        assert_eq!(parked.spare_docs[0].doc.test_ptrs().0, small_ptr);
        assert!(parked.spare_docs[0].doc.test_caps().0 > 0);
    });

    drop(SvgCompileScratchGuard::checkout());
    let e1 = COMPILE_REST_EPOCH.with(Cell::get);
    run_thread_rest_hooks();
    assert_eq!(COMPILE_REST_EPOCH.with(Cell::get), e1.wrapping_add(1));
    assert!(COMPILE_SCRATCH.with(|c| c.borrow().is_none()));
    assert!(COMPILE_HOOKS_REGISTERED.with(Cell::get));
}

fn check_fence(trigger: fn(), drop_b_first: bool) {
    run_thread_rest_hooks();
    let mut a = SvgCompileScratchGuard::checkout();
    a.scratch.tasks.reserve(16);
    let a_ptr = a.scratch.tasks.as_ptr();
    trigger();
    let mut b = SvgCompileScratchGuard::checkout();
    b.scratch.tasks.reserve(32);
    let b_ptr = b.scratch.tasks.as_ptr();
    assert_ne!(a_ptr, b_ptr);
    if drop_b_first { drop(b); drop(a); } else { drop(a); drop(b); }
    COMPILE_SCRATCH.with(|c| {
        let parked_ptr = c.borrow().as_ref().expect("B parked").tasks.as_ptr();
        assert_eq!(parked_ptr, b_ptr);
        assert_ne!(parked_ptr, a_ptr);
    });
}

#[test]
fn epoch_fencing_reentrancy_and_contention() {
    let triggers: [fn(); 2] = [run_thread_rest_hooks, run_thread_trim_hooks];
    for trigger in triggers {
        run_thread_rest_hooks();
        { let mut a = SvgCompileScratchGuard::checkout(); a.scratch.tasks.reserve(16); trigger(); }
        assert!(COMPILE_SCRATCH.with(|c| c.borrow().is_none()));
        check_fence(trigger, true);
        check_fence(trigger, false);
    }
    for drop_b_first in [true, false] {
        run_thread_rest_hooks();
        let mut a = SvgCompileScratchGuard::checkout();
        a.scratch.tasks.reserve(16);
        let a_ptr = a.scratch.tasks.as_ptr();
        let mut b = SvgCompileScratchGuard::checkout();
        b.scratch.tasks.reserve(16);
        let b_ptr = b.scratch.tasks.as_ptr();
        assert_ne!(a_ptr, b_ptr);
        if drop_b_first { drop(b); drop(a); } else { drop(a); drop(b); }
        let want = if drop_b_first { b_ptr } else { a_ptr };
        COMPILE_SCRATCH.with(|c| assert_eq!(c.borrow().as_ref().expect("parked").tasks.as_ptr(), want));
    }
    COMPILE_SCRATCH.with(|c| {
        let held = c.borrow_mut();
        assert!(held.is_some());
        let mut fresh = SvgCompileScratchGuard::checkout();
        fresh.scratch.tasks.reserve(16);
        drop(fresh);
        let e = COMPILE_REST_EPOCH.with(Cell::get);
        run_thread_trim_hooks();
        assert_eq!(COMPILE_REST_EPOCH.with(Cell::get), e.wrapping_add(1));
        run_thread_rest_hooks();
        assert_eq!(COMPILE_REST_EPOCH.with(Cell::get), e.wrapping_add(2));
        assert!(held.is_some());
    });
    run_thread_rest_hooks();
    assert!(COMPILE_SCRATCH.with(|c| c.borrow().is_none()));
}

#[cfg(panic = "unwind")]
#[test]
fn unwind_discards_scratch() {
    run_thread_rest_hooks();
    assert!(std::panic::catch_unwind(|| {
        let mut g = SvgCompileScratchGuard::checkout();
        g.scratch.tasks.reserve(64);
        panic!("svg compile unwind");
    }).is_err());
    assert!(COMPILE_SCRATCH.with(|c| c.borrow().is_none()));
    assert!(std::panic::catch_unwind(|| {
        let mut g = SvgCompileScratchGuard::checkout();
        g.scratch.tasks.reserve(64);
        run_thread_rest_hooks();
        panic!("svg compile unwind after rest");
    }).is_err());
    assert!(COMPILE_SCRATCH.with(|c| c.borrow().is_none()));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn thread_isolation() {
    run_thread_rest_hooks();
    let main_addr = {
        let mut g = SvgCompileScratchGuard::checkout();
        g.scratch.tasks.reserve(16);
        g.scratch.tasks.as_ptr().addr()
    };
    let main_epoch = COMPILE_REST_EPOCH.with(Cell::get);
    std::thread::spawn(move || {
        assert!(COMPILE_SCRATCH.with(|c| c.borrow().is_none()));
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="4" height="4" fill="#0f0"/></svg>"##;
        assert!(!compile_svg(svg, &SvgOptions::default()).expect("worker").cmds.is_empty());
        COMPILE_SCRATCH.with(|c| assert_ne!(c.borrow().as_ref().expect("worker").tasks.as_ptr().addr(), main_addr));
        run_thread_rest_hooks();
        assert!(COMPILE_SCRATCH.with(|c| c.borrow().is_none()));
    }).join().expect("join");
    assert_eq!(COMPILE_REST_EPOCH.with(Cell::get), main_epoch);
    COMPILE_SCRATCH.with(|c| assert_eq!(c.borrow().as_ref().expect("main").tasks.as_ptr().addr(), main_addr));
    run_thread_rest_hooks();
}
