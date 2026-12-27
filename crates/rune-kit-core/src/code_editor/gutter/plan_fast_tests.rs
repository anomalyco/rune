//! Parity, cache-hit scratch reuse, `.secure()` isolation, and trim/rest lifecycle tests for
//! streamed folded [`GutterPlan`] line-start projection and monotonic fold cursors.

use std::cell::RefCell;
use std::rc::Rc;

use rune::el::TextStr;
use rune::{Cx, El, Env, Runtime, TextStyle, el};

use super::super::LineNumberGutter;
use super::{
    AlignedGutterLine, CachedLineMetrics, DecimalCursor, GutterOptions, GutterPlan, GutterPlanCache,
    MAX_PROJECTED_STARTS_CAP, ProjectedStartsGuard, ProjectedStartsScratch, effective_row_h, empty_aligned_lines,
    empty_collapsed_fold_ends, empty_fold_markers, empty_rows, format_uniform_gutter_numbers,
    line_metrics_per_logical_line_uncached, plan_cache_slot, projected_starts_scratch_slot, push_line_row_ys,
    resolve_gutter_width_with_folds, uniform_gutter_num_range,
};
use crate::Kit;
use crate::code_editor::fold::{FoldByteMap, FoldMap, FoldMarker, FoldRange, resolve_line_starts, source_line_starts};

fn make_opts(active_line: Option<usize>, wrap_width: Option<f32>, line_starts: Option<&[usize]>, format_numbers: bool) -> GutterOptions<'_> {
    GutterOptions {
        first_line: 3, min_digits: Some(2), explicit_width: None, active_line,
        wrap_width, wrap_pending: false, wrap_anywhere: false, word_break: rune::WordBreak::Normal, line_starts, format_numbers,
    }
}

fn ref_projected_starts(fm: &FoldMap, source: &str, ls: &[usize], byte_map: Option<&FoldByteMap>) -> Vec<usize> {
    let starts = resolve_line_starts(source, Some(ls));
    let owned;
    let map = match byte_map {
        Some(bm) => bm,
        None => { owned = fm.byte_map_with_starts(source, &starts); &owned }
    };
    fm.visible_source_lines()
        .iter()
        .map(|&src| map.source_to_display_byte(starts.get(src).copied().unwrap_or(source.len())))
        .collect()
}

fn next_row_h(overrides: &[(u32, f32, f32)], ov_idx: &mut usize, vis_idx: usize, rows: usize, default_h: f32) -> (f32, f32) {
    if let Some(&(oi, lh, fh)) = overrides.get(*ov_idx) && oi as usize == vis_idx {
        *ov_idx += 1;
        return (lh, fh);
    }
    ((rows as f64 * f64::from(default_h)) as f32, default_h)
}

#[allow(clippy::too_many_arguments)]
fn ref_build_plan(
    authored: &str, display: &str, line_count: usize, style: TextStyle,
    opts: GutterOptions<'_>, folds: Option<&FoldMap>, byte_map: Option<&FoldByteMap>,
) -> GutterPlan {
    let folds = folds.filter(|f| f.has_folds());
    let has_folds = folds.is_some();
    let line_starts = opts.line_starts.filter(|s| !s.is_empty());
    let line_count = line_starts.map_or(line_count, <[usize]>::len).max(1);
    let first_line = opts.first_line.max(1);
    let line_px = style.line_px();
    let vis_count = folds.map_or(line_count, FoldMap::visible_line_count).max(1);
    let mut vis_sources: Option<Vec<usize>> = None;
    let active_vis = opts.active_line.map(|a| {
        let clamped = a.min(line_count - 1);
        folds.map_or(clamped, |f| f.source_to_visible_line(clamped)).min(vis_count - 1)
    });
    let metrics = if opts.wrap_pending {
        CachedLineMetrics::empty_uniform(vis_count, line_px)
    } else {
        let projected = match (folds, line_starts) {
            (Some(fm), Some(ls)) if fm.has_collapsed() && opts.wrap_width.is_some() => {
                let vs = vis_sources.get_or_insert_with(|| fm.visible_source_lines());
                let starts = resolve_line_starts(authored, Some(ls));
                let owned;
                let map = match byte_map {
                    Some(bm) => bm,
                    None => { owned = fm.byte_map_with_starts(authored, &starts); &owned }
                };
                Some(vs.iter().map(|&src| map.source_to_display_byte(starts.get(src).copied().unwrap_or(authored.len()))).collect::<Vec<_>>())
            }
            _ => None,
        };
        let ms = if folds.is_some_and(FoldMap::has_collapsed) { projected.as_deref() } else { line_starts };
        let ww = opts.wrap_width.filter(|&w| w > 0.0 && w.is_finite());
        line_metrics_per_logical_line_uncached(display, vis_count, style, ww, opts.wrap_anywhere, ms)
    };
    let (default_h, overrides) = (metrics.default_row_height(), metrics.height_overrides());
    if !opts.format_numbers {
        let count = metrics.line_count();
        let vs: Rc<[usize]> = vis_sources.or_else(|| folds.map(FoldMap::visible_source_lines)).map_or_else(empty_rows, Rc::from);
        if !has_folds && metrics.is_uniform_one() && overrides.is_empty() {
            let row_h = effective_row_h(default_h, line_px);
            let (ay, ah) = active_vis.map_or((0.0, 0.0), |al| ((al as f64 * f64::from(row_h)) as f32, row_h));
            return GutterPlan {
                active_vis, active_y: ay, active_h: ah, has_folds, first_line, line_px,
                uniform_rows: Some((count, row_h)), total_height: (count as f64 * f64::from(row_h)) as f32,
                vis_count: count, vis_sources: vs, ..GutterPlan::default()
            };
        }
        let (mut cy, mut ay, mut ah, mut ov) = (0.0f64, 0.0f32, 0.0f32, 0usize);
        let mut bounds = Vec::with_capacity(count);
        for vi in 0..count {
            let rows = metrics.visual_rows(vi);
            let (rlh, rfh) = next_row_h(overrides, &mut ov, vi, rows, default_h);
            let b = push_line_row_ys(rows, rlh, rfh, line_px, &mut cy, None);
            bounds.push(b);
            if active_vis == Some(vi) { ay = b.0; ah = b.1; }
        }
        return GutterPlan {
            active_vis, active_y: ay, active_h: ah, has_folds, first_line, line_px,
            total_height: cy as f32, vis_count: count, vis_sources: vs, line_bounds: bounds.into(), ..GutterPlan::default()
        };
    }
    let gutter_width = resolve_gutter_width_with_folds(first_line, line_count, style, opts.min_digits, opts.explicit_width, has_folds);
    let has_inflated = metrics.has_inflated(line_px);
    if !has_folds && vis_sources.is_none() && metrics.is_uniform_one() && overrides.is_empty() && first_line.checked_add(vis_count).is_some() {
        let row_h = effective_row_h(default_h, line_px);
        let (anr, ay, ah) = active_vis.map_or((0..0, 0.0, line_px), |al| {
            (uniform_gutter_num_range(first_line, al), (al as f64 * f64::from(row_h)) as f32, row_h)
        });
        let aligned: Rc<[AlignedGutterLine]> = if has_inflated {
            (0..vis_count).map(|i| AlignedGutterLine { line_number: first_line + i, y: (i as f64 * f64::from(row_h)) as f32, height: row_h }).collect()
        } else {
            empty_aligned_lines()
        };
        return GutterPlan {
            gutter_width, gutter_text: TextStr::from(format_uniform_gutter_numbers(first_line, vis_count)),
            active_num_range: anr, active_vis, active_y: ay, active_h: ah, first_line, line_px,
            uniform_rows: Some((vis_count, row_h)), total_height: (vis_count as f64 * f64::from(row_h)) as f32,
            aligned_lines: aligned, vis_count, ..GutterPlan::default()
        };
    }
    let vs = vis_sources.or_else(|| folds.map(FoldMap::visible_source_lines));
    let (mut bytes, mut cur) = (Vec::new(), DecimalCursor::new(first_line));
    let (mut markers, mut r2s, mut rys) = (Vec::new(), Vec::new(), Vec::new());
    let (mut aligned, mut ends, mut nr, mut lb) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut anr, mut cy, mut ay, mut ah, mut ov) = (0..0, 0.0f64, 0.0f32, line_px, 0usize);
    for vi in 0..metrics.line_count() {
        let src = vs.as_ref().and_then(|v| v.get(vi).copied()).unwrap_or(vi);
        let rows = metrics.visual_rows(vi);
        let (rlh, rfh) = next_row_h(overrides, &mut ov, vi, rows, default_h);
        let (ry, lh, fh) = push_line_row_ys(rows, rlh, rfh, line_px, &mut cy, Some(&mut rys));
        let active = active_vis == Some(vi);
        if active { ay = ry; ah = lh; }
        let ln = first_line.saturating_add(src);
        if has_inflated { aligned.push(AlignedGutterLine { line_number: ln, y: ry, height: fh }); }
        let ns = bytes.len();
        cur.advance_to(ln);
        bytes.extend_from_slice(cur.digits());
        let ne = bytes.len();
        if active { anr = ns..ne; }
        nr.push((u32::try_from(ns).unwrap_or(u32::MAX), u32::try_from(ne).unwrap_or(u32::MAX)));
        lb.push((ry, lh, fh));
        if let Some(fold) = folds.and_then(|f| f.fold_at(src)) {
            markers.push(FoldMarker { start_line: src, line_number: ln, collapsed: fold.collapsed, y: ry, height: fh });
            if fold.collapsed {
                let end = folds
                    .and_then(|f| {
                        let hi = f.hidden_intervals();
                        hi.binary_search_by_key(&(src + 1), |r| r.start).ok().map(|i| hi[i].end.saturating_sub(1))
                    })
                    .map_or(fold.end_line, |e| e.max(fold.end_line));
                ends.push((src, end));
            }
        }
        r2s.extend(std::iter::repeat_n(src, rows));
        bytes.extend(std::iter::repeat_n(b'\n', rows.saturating_sub(1)));
        if vi + 1 < vis_count { bytes.push(b'\n'); }
    }
    GutterPlan {
        gutter_width, gutter_text: TextStr::from(String::from_utf8(bytes).expect("ascii")),
        active_num_range: anr, active_vis, active_y: ay, active_h: ah, has_folds,
        fold_markers: if markers.is_empty() { empty_fold_markers() } else { markers.into() },
        first_line, line_px, row_to_source_line: r2s.into(), row_ys: rys.into(), uniform_rows: None,
        total_height: cy as f32, aligned_lines: if aligned.is_empty() { empty_aligned_lines() } else { aligned.into() },
        collapsed_fold_ends: if ends.is_empty() { empty_collapsed_fold_ends() } else { ends.into() },
        vis_count: lb.len(), vis_sources: vs.map_or_else(empty_rows, Rc::from), num_ranges: nr.into(), line_bounds: lb.into(),
    }
}

fn assert_plan_eq(g: &GutterPlan, w: &GutterPlan, label: &str) {
    assert_eq!(g.gutter_width.to_bits(), w.gutter_width.to_bits(), "{label}: gutter_width");
    assert_eq!(g.gutter_text.as_str(), w.gutter_text.as_str(), "{label}: gutter_text");
    assert_eq!((&g.active_num_range, g.active_vis, g.active_y.to_bits(), g.active_h.to_bits()), (&w.active_num_range, w.active_vis, w.active_y.to_bits(), w.active_h.to_bits()), "{label}: active");
    assert_eq!((g.has_folds, g.first_line, g.line_px.to_bits(), g.vis_count, g.total_height.to_bits()), (w.has_folds, w.first_line, w.line_px.to_bits(), w.vis_count, w.total_height.to_bits()), "{label}: meta");
    assert_eq!(g.uniform_rows.map(|(c, h)| (c, h.to_bits())), w.uniform_rows.map(|(c, h)| (c, h.to_bits())), "{label}: uniform_rows");
    assert_eq!(&*g.row_to_source_line, &*w.row_to_source_line, "{label}: row_to_source_line");
    assert_eq!(g.row_ys.iter().map(|y| y.to_bits()).collect::<Vec<_>>(), w.row_ys.iter().map(|y| y.to_bits()).collect::<Vec<_>>(), "{label}: row_ys");
    assert_eq!(&*g.collapsed_fold_ends, &*w.collapsed_fold_ends, "{label}: collapsed_fold_ends");
    assert_eq!(&*g.vis_sources, &*w.vis_sources, "{label}: vis_sources");
    assert_eq!(&*g.num_ranges, &*w.num_ranges, "{label}: num_ranges");
    assert_eq!(g.line_bounds.iter().map(|&(y, h, f)| (y.to_bits(), h.to_bits(), f.to_bits())).collect::<Vec<_>>(), w.line_bounds.iter().map(|&(y, h, f)| (y.to_bits(), h.to_bits(), f.to_bits())).collect::<Vec<_>>(), "{label}: line_bounds");
    assert_eq!(g.fold_markers.iter().map(|m| (m.start_line, m.line_number, m.collapsed, m.y.to_bits(), m.height.to_bits())).collect::<Vec<_>>(), w.fold_markers.iter().map(|m| (m.start_line, m.line_number, m.collapsed, m.y.to_bits(), m.height.to_bits())).collect::<Vec<_>>(), "{label}: fold_markers");
    assert_eq!(g.aligned_lines.iter().map(|a| (a.line_number, a.y.to_bits(), a.height.to_bits())).collect::<Vec<_>>(), w.aligned_lines.iter().map(|a| (a.line_number, a.y.to_bits(), a.height.to_bits())).collect::<Vec<_>>(), "{label}: aligned_lines");
}

#[test]
fn project_visible_line_starts_matches_reference_edge_cases_and_fuzz() {
    let mut out = vec![999, 888];
    let check = |label: &str, src: &str, fm: &FoldMap, ls: &[usize], bm: Option<&FoldByteMap>, buf: &mut Vec<usize>| {
        fm.project_visible_line_starts_into(src, ls, bm, buf);
        assert_eq!(buf.as_slice(), ref_projected_starts(fm, src, ls, bm).as_slice(), "{label}");
    };
    let utf8 = "α😀\r\nβ中\nγ\r\nδ😀ε\nζ\nη";
    let base_starts = source_line_starts(utf8);
    let shifted: Vec<usize> = base_starts.iter().map(|&s| s + 50).collect();
    let fm_mix = FoldMap::new(6, &[FoldRange::collapsed(0, 2), FoldRange::collapsed(2, 3), FoldRange::expanded(4, 5)]);
    let bm_mix = fm_mix.byte_map(utf8, Some(&shifted));
    let bm_stale = FoldByteMap::from_concealed("α😀\r\nβ", &[1..5]);
    check("empty-doc", "", &FoldMap::empty(0), &[], None, &mut out);
    check("empty-ls", utf8, &fm_mix, &[], None, &mut out);
    check("empty-ls-bm", utf8, &fm_mix, &[], Some(&bm_mix), &mut out);
    check("shifted-none", utf8, &fm_mix, &shifted, None, &mut out);
    check("shifted-some", utf8, &fm_mix, &shifted, Some(&bm_mix), &mut out);
    check("stale-bm", utf8, &fm_mix, &shifted, Some(&bm_stale), &mut out);
    let non_mono = [40usize, 500, 12, 43, 41, 9999];
    let bm_nm = fm_mix.byte_map(utf8, Some(&non_mono));
    check("spike-hidden-none", utf8, &fm_mix, &non_mono, None, &mut out);
    check("spike-hidden-some", utf8, &fm_mix, &non_mono, Some(&bm_nm), &mut out);
    check("usize-max", utf8, &fm_mix, &[usize::MAX, 0, usize::MAX, 1, 2, 3], None, &mut out);
    check("short-ls", utf8, &fm_mix, &[0, 3], None, &mut out);
    check("long-ls", utf8, &FoldMap::new(3, &[FoldRange::collapsed(0, 1)]), &base_starts, None, &mut out);

    let tokens = ["a", "bc", "é", "中", "😀", "\n", "\r\n", ""];
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut rng = || { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; seed };
    for case in 0..300 {
        let tok_n = (rng() % 18) as usize;
        let src: String = (0..tok_n).map(|_| tokens[(rng() as usize) % tokens.len()]).collect();
        let total = (rng() % 12) as usize;
        let fold_n = (rng() % 6) as usize;
        let ranges: Vec<FoldRange> = (0..fold_n)
            .map(|_| FoldRange::new((rng() as usize) % 14, (rng() as usize) % 14, (rng() & 1) == 1))
            .collect();
        let fm = FoldMap::new(total, &ranges);
        let base = if (rng() & 1) == 0 { 0 } else { (rng() as usize) % 64 };
        let ls_n = (rng() % 14) as usize;
        let ls: Vec<usize> = (0..ls_n)
            .map(|_| base.saturating_add((rng() as usize) % (src.len() + 6)).saturating_sub((rng() as usize) % 4))
            .collect();
        let bm = fm.byte_map(&src, Some(&ls));
        let label = format!("fuzz-{case}");
        check(&label, &src, &fm, &ls, None, &mut out);
        check(&label, &src, &fm, &ls, Some(&bm), &mut out);
    }
}

#[test]
fn gutter_plan_parity_across_fold_shapes_and_secure_modes() {
    std::thread::spawn(|| {
        let style = Kit::neutral(true).ty.mono;
        let utf8 = "fn α😀() {\n    let x = \"beta gamma delta epsilon zeta\";\r\n    let y = \"ηθ\";\n}\nfn b() {\n    ok();\n}\nend";
        let rs = source_line_starts(utf8);
        let shifted: Vec<usize> = rs.iter().map(|&s| s + 25).collect();
        let spike_nl = vec![rs[0], rs[5], rs[1], rs[2], rs[3], rs[4], rs[6], rs[7]];
        let spike_mid = vec![0usize, utf8.len() + 10, 4, 12, 20, 30, 40, 50];
        let cases: Vec<(&str, &str, FoldMap, Option<Vec<usize>>, bool)> = vec![
            ("empty", "", FoldMap::empty(0), Some(vec![]), true),
            ("no-folds", utf8, FoldMap::empty(rs.len()), Some(rs.clone()), true),
            ("all-folded", utf8, FoldMap::new(rs.len(), &[FoldRange::collapsed(0, 7)]), Some(rs.clone()), true),
            ("nested-overlap", utf8, FoldMap::new(rs.len(), &[FoldRange::collapsed(0, 3), FoldRange::collapsed(1, 5), FoldRange::expanded(0, 2)]), Some(shifted.clone()), true),
            ("adjacent", utf8, FoldMap::new(rs.len(), &[FoldRange::collapsed(0, 2), FoldRange::collapsed(3, 5)]), Some(shifted), true),
            ("spike-hidden-nl", utf8, FoldMap::new(rs.len(), &[FoldRange::collapsed(0, 3), FoldRange::collapsed(4, 6)]), Some(spike_nl), false),
            ("spike-hidden-mid", utf8, FoldMap::new(rs.len(), &[FoldRange::collapsed(0, 3), FoldRange::collapsed(4, 6)]), Some(spike_mid), false),
            ("short-ls", utf8, FoldMap::new(rs.len(), &[FoldRange::collapsed(1, 6)]), Some(rs[..3].to_vec()), true),
            ("long-ls", utf8, FoldMap::new(4, &[FoldRange::expanded(0, 2), FoldRange::collapsed(1, 3)]), Some(rs.clone()), true),
            ("expanded-long-ls", utf8, FoldMap::new(4, &[FoldRange::expanded(0, 2)]), Some(rs), true),
        ];
        for (name, src, fm, ls_opt, check_cached_wrap) in &cases {
            let ls_ref = ls_opt.as_deref();
            let bm = fm.byte_map(src, ls_ref);
            let disp = bm.display_text(src);
            for wrap in [None, Some(48.0), Some(0.0)] {
                for fmt in [true, false] {
                    for use_bm in [false, true] {
                        for active in [None, Some(0), Some(2), Some(6), Some(usize::MAX)] {
                            let opts = make_opts(active, wrap, ls_ref, fmt);
                            let bm_opt = use_bm.then_some(&bm);
                            let want = ref_build_plan(src, &disp, fm.line_count(), style, opts, Some(fm), bm_opt);
                            let sec = GutterPlan::build_with_folds_secure(src, &disp, fm.line_count(), style, opts, Some(fm), bm_opt);
                            let tag = format!("{name}/w={wrap:?}/fmt={fmt}/bm={use_bm}/a={active:?}");
                            assert_plan_eq(&sec, &want, &tag);
                            if *check_cached_wrap || wrap.is_none() {
                                let got = GutterPlan::build_with_folds(src, &disp, fm.line_count(), style, opts, Some(fm), bm_opt);
                                assert_plan_eq(&got, &want, &tag);
                            }
                        }
                    }
                }
            }
        }
    })
    .join()
    .unwrap();
}

#[test]
fn scratch_reuse_secure_isolation_reentrancy_and_lifecycle() {
    std::thread::spawn(|| {
        let style = Kit::neutral(true).ty.mono;
        let doc = (0..24).map(|i| format!("line {i} alpha beta")).collect::<Vec<_>>().join("\n");
        let starts = source_line_starts(&doc);
        let folds = vec![FoldRange::collapsed(2, 10), FoldRange::expanded(14, 18)];
        let fm = FoldMap::new(24, &folds);
        let bm = fm.byte_map(&doc, Some(&starts));
        let disp = bm.display_text(&doc);
        let vis_len = fm.visible_line_count();

        let sec0 = GutterPlan::build_with_folds_secure(&doc, &disp, 24, style, make_opts(Some(0), Some(60.0), Some(&starts), true), Some(&fm), None);
        assert_eq!(sec0.vis_count, vis_len);
        let slot = projected_starts_scratch_slot();
        assert_eq!(slot.borrow().starts.capacity(), 0);
        assert_eq!(plan_cache_slot().borrow().bytes(), 0);

        let p1 = GutterPlan::build_with_folds(&doc, &disp, 24, style, make_opts(Some(0), Some(60.0), Some(&starts), true), Some(&fm), Some(&bm));
        let (cap1, ptr1, epoch1) = { let s = slot.borrow(); (s.starts.capacity(), s.starts.as_ptr(), s.epoch) };
        assert!(cap1 >= vis_len && cap1 <= MAX_PROJECTED_STARTS_CAP && slot.borrow().starts.is_empty());
        let p2 = GutterPlan::build_with_folds(&doc, &disp, 24, style, make_opts(Some(15), Some(60.0), Some(&starts), true), Some(&fm), None);
        assert!(Rc::ptr_eq(&p1.fold_markers, &p2.fold_markers) && Rc::ptr_eq(&p1.vis_sources, &p2.vis_sources));
        assert_eq!((slot.borrow().starts.as_ptr(), slot.borrow().starts.capacity()), (ptr1, cap1));

        let big_starts: Vec<usize> = (0..(MAX_PROJECTED_STARTS_CAP + 8)).collect();
        let big_fm = FoldMap::new(big_starts.len(), &[FoldRange::collapsed(0, 2)]);
        let sec_big = GutterPlan::build_with_folds_secure("", "", big_starts.len(), style, make_opts(None, Some(60.0), Some(&big_starts), false), Some(&big_fm), None);
        assert_eq!(sec_big.vis_count, big_fm.visible_line_count());
        assert_eq!((slot.borrow().starts.as_ptr(), slot.borrow().starts.capacity(), slot.borrow().epoch), (ptr1, cap1, epoch1));

        {
            let held = slot.borrow_mut();
            let cont = GutterPlan::build_with_folds(&doc, &disp, 24, style, make_opts(Some(1), Some(60.0), Some(&starts), true), Some(&fm), Some(&bm));
            assert_eq!((cont.vis_count, held.starts.capacity()), (vis_len, cap1));
        }

        let mut g_over = ProjectedStartsGuard::acquire(false);
        let over_n = MAX_PROJECTED_STARTS_CAP + 32;
        g_over.buf.extend(0..over_n);
        drop(g_over);
        assert_eq!(slot.borrow().starts.capacity(), 0);
        let plan_over = GutterPlan::build_with_folds("", "", big_starts.len(), style, make_opts(None, Some(60.0), Some(&big_starts), false), Some(&big_fm), None);
        assert_eq!(plan_over.vis_count, big_fm.visible_line_count());
        assert_eq!(slot.borrow().starts.capacity(), 0);

        let mut outer = ProjectedStartsGuard::acquire(false);
        outer.buf.extend(0..40);
        let mut inner = ProjectedStartsGuard::acquire(false);
        inner.buf.extend(0..8);
        drop(inner);
        let inner_cap = slot.borrow().starts.capacity();
        drop(outer);
        assert!(slot.borrow().starts.capacity() >= 40 && slot.borrow().starts.capacity() >= inner_cap);

        let mut stale = ProjectedStartsGuard::acquire(false);
        stale.buf.extend(0..16);
        slot.borrow_mut().clear_and_shrink(1);
        drop(stale);
        assert_eq!(slot.borrow().starts.capacity(), 0);

        #[cfg(panic = "unwind")]
        {
            let res: std::thread::Result<()> = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut g = ProjectedStartsGuard::acquire(false);
                g.buf.extend(0..16);
                panic!("unwind-guard");
            }));
            assert!(res.is_err() && slot.try_borrow_mut().is_ok() && slot.borrow().starts.capacity() == 0);
        }

        struct App {
            show: bool,
            doc: String,
            starts: Vec<usize>,
            folds: Vec<FoldRange>,
            scratch: Rc<RefCell<Option<Rc<RefCell<ProjectedStartsScratch>>>>>,
            plans: Rc<RefCell<Option<Rc<RefCell<GutterPlanCache>>>>>,
        }
        fn view(s: &App, _: &mut Cx<App>) -> El {
            let out = if s.show {
                LineNumberGutter::new(&s.doc).line_starts(&s.starts).folds(&s.folds).wrap_width(Some(60.0)).build(&Kit::neutral(true))
            } else {
                el()
            };
            *s.scratch.borrow_mut() = Some(projected_starts_scratch_slot());
            *s.plans.borrow_mut() = Some(plan_cache_slot());
            out
        }
        let (sc, pc) = (Rc::new(RefCell::new(None)), Rc::new(RefCell::new(None)));
        let mut rt = Runtime::new(
            App { show: true, doc, starts, folds, scratch: Rc::clone(&sc), plans: Rc::clone(&pc) },
            view, (240.0, 160.0), Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let rt_scratch = sc.borrow().clone().expect("scratch slot");
        let rt_plans = pc.borrow().clone().expect("plan slot");
        assert!(rt_scratch.borrow().starts.capacity() >= vis_len && rt_plans.borrow().bytes() > 0);
        rt.core_mut().trim_unused();
        assert_eq!(rt_scratch.borrow().starts.capacity(), 0);
        rt.update(|s, _| s.show = false);
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| s.show = true);
        rt.frame(2.0 / 60.0);
        assert!(rt_scratch.borrow().starts.capacity() >= vis_len);
        rt.rest();
        assert_eq!((rt_scratch.borrow().starts.capacity(), rt_plans.borrow().bytes()), (0, 0));
    })
    .join()
    .unwrap();
}