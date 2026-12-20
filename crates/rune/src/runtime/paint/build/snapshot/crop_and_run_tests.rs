//! Regression tests for `PaintCommand::Image` source crop preservation (`#5919`) and Parley
//! `GlyphRun` cluster slicing across split runs (`#5924`).

use crate::{
    Align, Color, Cx, DecorationStyle, Direction, El, Env, FrameSnapshot, PaintCommand,
    PaintTextRun, Pixels, Runtime, Span, SurfaceFit, TextStyle, Tx, col, el, rich, text,
};

const INTER: &[u8] = include_bytes!("../../../../../assets/Inter-Regular.ttf");
const ACCENT: Color = Color { r: 0.1, g: 0.5, b: 1.0, a: 1.0 };
const ACCENT2: Color = Color { r: 0.9, g: 0.2, b: 0.4, a: 1.0 };
const BG: Color = Color { r: 0.2, g: 0.2, b: 0.2, a: 0.5 };

fn approx(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

fn approx_rect(a: [f32; 4], b: [f32; 4], eps: f32) -> bool {
    approx(a[0], b[0], eps)
        && approx(a[1], b[1], eps)
        && approx(a[2], b[2], eps)
        && approx(a[3], b[3], eps)
}

fn approx_color(a: Color, b: Color, eps: f32) -> bool {
    approx(a.r, b.r, eps) && approx(a.g, b.g, eps) && approx(a.b, b.b, eps) && approx(a.a, b.a, eps)
}

fn assert_balanced(snap: &FrameSnapshot) {
    let mut depth: i32 = 0;
    for (idx, cmd) in snap.commands.iter().enumerate() {
        match cmd {
            PaintCommand::PushTransform(_)
            | PaintCommand::PushClip(_)
            | PaintCommand::PushOpacityGroup(_) => depth += 1,
            PaintCommand::Pop => {
                depth -= 1;
                assert!(depth >= 0, "unmatched Pop at command index {idx}");
            }
            _ => {}
        }
    }
    assert_eq!(depth, 0, "unclosed Push* commands remaining: depth={depth}");
}

fn runs_for<'a>(snap: &'a FrameSnapshot, key: &str) -> Vec<&'a PaintTextRun> {
    snap.commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Text(r) if r.key.as_deref() == Some(key) => Some(r),
            _ => None,
        })
        .collect()
}

fn run_text(run: &PaintTextRun) -> &str {
    &run.display[run.bytes.clone()]
}

fn assert_disjoint_full_coverage(runs: &[&PaintTextRun], expected_len: usize) {
    assert!(!runs.is_empty(), "expected at least one PaintTextRun");
    let mut run_ranges: Vec<(usize, usize)> = Vec::new();
    let mut cluster_ranges: Vec<(usize, usize)> = Vec::new();
    for r in runs {
        assert!(!r.bytes.is_empty(), "empty PaintTextRun bytes in {runs:?}");
        assert!(!r.clusters.is_empty(), "empty PaintTextRun clusters in {runs:?}");
        run_ranges.push((r.bytes.start, r.bytes.end));
        for cl in &r.clusters {
            assert!(
                cl.bytes.start >= r.bytes.start && cl.bytes.end <= r.bytes.end,
                "cluster {:?} outside run {:?}",
                cl.bytes,
                r.bytes
            );
            cluster_ranges.push((cl.bytes.start, cl.bytes.end));
        }
    }
    run_ranges.sort_unstable();
    let mut cursor = 0usize;
    for (s, e) in &run_ranges {
        assert_eq!(*s, cursor, "overlapping or gapped run ranges: {run_ranges:?}");
        cursor = *e;
    }
    assert_eq!(cursor, expected_len, "runs did not cover 0..{expected_len}: {run_ranges:?}");

    cluster_ranges.sort_unstable();
    let mut cl_cursor = 0usize;
    for (s, e) in &cluster_ranges {
        assert_eq!(*s, cl_cursor, "overlapping or gapped cluster ranges: {cluster_ranges:?}");
        cl_cursor = *e;
    }
    assert_eq!(
        cl_cursor, expected_len,
        "clusters did not cover 0..{expected_len}: {cluster_ranges:?}"
    );
}

#[test]
fn hot_struct_sizes_unchanged() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160);
        assert!(std::mem::size_of::<crate::runtime::types::Node>() <= 104);
    }
    assert!(std::mem::size_of::<El>() <= 160);
    assert!(std::mem::size_of::<crate::runtime::types::Node>() <= 104);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[test]
fn image_command_preserves_surface_fit_and_place_source_crop() {
    let px = Pixels::from_rgba(4, 2, vec![255; 4 * 2 * 4]);

    fn view(px: &Pixels, _: &mut Cx<Pixels>) -> El {
        col().size(200.0, 260.0)
            .child(el().key("fill_center").size(40.0, 40.0).pixels_fit(px, SurfaceFit::Fill))
            .child(
                el().key("fill_start")
                    .size(40.0, 40.0)
                    .pixels_fit(px, SurfaceFit::Fill)
                    .surface_anchor(Align::Start, Align::Center),
            )
            .child(
                el().key("fill_end")
                    .size(40.0, 40.0)
                    .pixels_fit(px, SurfaceFit::Fill)
                    .surface_anchor(Align::End, Align::Center),
            )
            .child(el().key("fit_contain").size(40.0, 40.0).pixels_fit(px, SurfaceFit::Fit))
            .child(el().key("stretch").size(40.0, 40.0).pixels_fit(px, SurfaceFit::Stretch))
            .child(el().key("plain").size(40.0, 40.0).pixels(px))
    }

    let mut rt = Runtime::new(px.clone(), view, (200.0, 260.0), Env::new(true, 2.0));
    let out = rt.frame_snapshot(0.0);
    let snap = &out.snapshot;
    let els = rt.elements();
    assert_balanced(snap);
    assert!(snap.diagnostics.is_empty(), "unexpected diagnostics: {:?}", snap.diagnostics);
    assert_eq!(rt.core().images.copies, 0);
    assert_eq!(rt.core().instances.len(), 0);

    let img_for = |key: &str| -> ([f32; 4], [u32; 2], [f32; 4], usize) {
        snap.commands
            .iter()
            .find_map(|c| match c {
                PaintCommand::Image { element_index: Some(idx), rect, size_px, rgba8, crop, .. }
                    if els[*idx].key.as_deref() == Some(key) =>
                {
                    Some((*rect, *size_px, *crop, rgba8.len()))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing PaintCommand::Image for key {key:?}"))
    };

    let (fill_c_rect, fill_c_sz, fill_c_crop, fill_c_len) = img_for("fill_center");
    assert_eq!(fill_c_sz, [4, 2]);
    assert_eq!(fill_c_len, 32);
    assert!(approx(fill_c_rect[2], 40.0, 1e-4) && approx(fill_c_rect[3], 40.0, 1e-4));
    assert!(
        approx_rect(fill_c_crop, [0.25, 0.0, 0.75, 1.0], 1e-5),
        "Fill centered 4x2 in square must crop middle two columns, got {fill_c_crop:?}"
    );

    let (_, _, fill_s_crop, _) = img_for("fill_start");
    assert!(
        approx_rect(fill_s_crop, [0.0, 0.0, 0.5, 1.0], 1e-5),
        "Fill start-anchored must crop left two columns, got {fill_s_crop:?}"
    );

    let (_, _, fill_e_crop, _) = img_for("fill_end");
    assert!(
        approx_rect(fill_e_crop, [0.5, 0.0, 1.0, 1.0], 1e-5),
        "Fill end-anchored must crop right two columns, got {fill_e_crop:?}"
    );

    let (fit_rect, _, fit_crop, _) = img_for("fit_contain");
    assert!(approx(fit_rect[2], 40.0, 1e-4) && approx(fit_rect[3], 20.0, 1e-4));
    assert!(
        approx_rect(fit_crop, [0.0, 0.0, 1.0, 1.0], 1e-5),
        "Fit (contain) must emit full uncropped source bounds, got {fit_crop:?}"
    );

    let (stretch_rect, _, stretch_crop, _) = img_for("stretch");
    assert!(approx(stretch_rect[2], 40.0, 1e-4) && approx(stretch_rect[3], 40.0, 1e-4));
    assert!(approx_rect(stretch_crop, [0.0, 0.0, 1.0, 1.0], 1e-5));

    let (_, _, plain_crop, _) = img_for("plain");
    assert!(approx_rect(plain_crop, [0.0, 0.0, 1.0, 1.0], 1e-5));

    // Unscaled 4x2 image centred in a 2x2 child box at 1x scale crops the middle 2x2 texels.
    let mut rt_unscaled = Runtime::new(
        px,
        |px, _| {
            col().size(40.0, 40.0).child(
                el().key("unscaled")
                    .size(2.0, 2.0)
                    .pixels_fit(px, SurfaceFit::Fit)
                    .surface_unscaled(true),
            )
        },
        (40.0, 40.0),
        Env::new(true, 1.0),
    );
    let snap_u = rt_unscaled.frame_snapshot(0.0).snapshot;
    let (unscaled_rect, unscaled_crop) = snap_u
        .commands
        .iter()
        .find_map(|c| match c {
            PaintCommand::Image { rect, crop, .. } => Some((*rect, *crop)),
            _ => None,
        })
        .expect("unscaled image command");
    assert!(
        approx(unscaled_rect[2], 2.0, 1e-4) && approx(unscaled_rect[3], 2.0, 1e-4),
        "unscaled child box must lay out at 2x2, got {unscaled_rect:?}"
    );
    assert!(
        approx_rect(unscaled_crop, [0.25, 0.0, 0.75, 1.0], 1e-5),
        "unscaled 4x2 in 2x2 must crop middle two columns, got {unscaled_crop:?}"
    );
}

#[test]
fn engine_split_glyph_runs_emit_disjoint_slices_for_styled_spans() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col().size(400.0, 200.0)
            .child(
                text("hello world")
                    .spans([Span::new(6, 11).color(ACCENT)])
                    .key("color_only")
                    .font(style)
                    .color(Color::WHITE),
            )
            .child(
                rich("hello world", vec![Span::new(6, 11).color(ACCENT).underline(ACCENT)])
                    .key("underline_split")
                    .font(style)
                    .color(Color::WHITE),
            )
            .child(
                rich(
                    "alpha beta gamma delta",
                    vec![
                        Span::new(6, 10).color(ACCENT).underline(ACCENT),
                        Span::new(11, 16).color(ACCENT2).bg(BG, 2.0),
                    ],
                )
                .key("multi_span")
                .font(style)
                .color(Color::WHITE),
            )
            .child(
                text("hello world")
                    .spans([Span::new(0, 11).color(ACCENT), Span::new(6, 11).underline(ACCENT2)])
                    .key("overlap_color_underline")
                    .font(style)
                    .color(Color::WHITE),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    let out = rt.frame_snapshot(0.0);
    let snap = &out.snapshot;
    assert_balanced(snap);
    assert_eq!(rt.core().text.atlas.rasterized(), 0);

    // 1) Color-only span splits cleanly into "hello " and "world".
    let co = runs_for(snap, "color_only");
    let co_texts: Vec<&str> = co.iter().map(|r| run_text(r)).collect();
    assert_eq!(co_texts, vec!["hello ", "world"]);
    assert!(approx_color(co[0].color, Color::WHITE, 1e-4));
    assert!(approx_color(co[1].color, ACCENT, 1e-4));
    assert!(co[1].baseline_origin[0] > co[0].baseline_origin[0]);
    assert_disjoint_full_coverage(&co, "hello world".len());

    // 2) Brush-splitting underline span emits disjoint "hello " and "world" (never duplicated).
    let ul = runs_for(snap, "underline_split");
    let ul_texts: Vec<&str> = ul.iter().map(|r| run_text(r)).collect();
    assert_eq!(ul_texts, vec!["hello ", "world"]);
    assert!(approx_color(ul[0].color, Color::WHITE, 1e-4));
    assert_eq!(ul[0].underline, None);
    assert!(approx_color(ul[1].color, ACCENT, 1e-4));
    assert_eq!(ul[1].underline, Some(DecorationStyle::Solid));
    assert!(ul[1].baseline_origin[0] > ul[0].baseline_origin[0]);
    assert_disjoint_full_coverage(&ul, "hello world".len());

    // 3) Multiple layout-brush spans in one shaped run emit strictly disjoint slices in order.
    let ms = runs_for(snap, "multi_span");
    let ms_texts: Vec<&str> = ms.iter().map(|r| run_text(r)).collect();
    assert_eq!(ms_texts, vec!["alpha ", "beta", " ", "gamma", " delta"]);
    assert!(approx_color(ms[1].color, ACCENT, 1e-4));
    assert_eq!(ms[1].underline, Some(DecorationStyle::Solid));
    assert!(approx_color(ms[3].color, ACCENT2, 1e-4));
    assert_eq!(ms[3].underline, None);
    for pair in ms.windows(2) {
        assert!(
            pair[1].baseline_origin[0] > pair[0].baseline_origin[0],
            "expected strictly advancing baseline origins: {ms:?}"
        );
    }
    assert_disjoint_full_coverage(&ms, "alpha beta gamma delta".len());

    // 4) Unflattened outer color span + inner underline-only span preserves outer color on both
    //    split GlyphRun slices.
    let ov = runs_for(snap, "overlap_color_underline");
    let ov_texts: Vec<&str> = ov.iter().map(|r| run_text(r)).collect();
    assert_eq!(ov_texts, vec!["hello ", "world"]);
    assert!(approx_color(ov[0].color, ACCENT, 1e-4));
    assert_eq!(ov[0].underline, None);
    assert!(approx_color(ov[1].color, ACCENT, 1e-4));
    assert_eq!(ov[1].underline, Some(DecorationStyle::Solid));
    assert_disjoint_full_coverage(&ov, "hello world".len());
}

#[test]
fn engine_split_glyph_runs_handle_ligatures_rtl_and_clipped_prefix() {
    const LIG: &str = "office workflow";
    const HEB: &str = "שלוםעולם";
    const ARB: &str = "لامرحبا";
    const CLIP: &str = "hello abcdefghijklmnopqrstuvwxyz0123456789";

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        let heb_mid = "שלום".len();
        let arb_mid = "لا".len();
        col().size(420.0, 220.0)
            .child(
                rich(LIG, vec![Span::new(7, LIG.len()).color(ACCENT).underline(ACCENT)])
                    .key("lig")
                    .font(style)
                    .color(Color::WHITE),
            )
            .child(
                rich(HEB, vec![Span::new(heb_mid, HEB.len()).color(ACCENT).underline(ACCENT)])
                    .key("heb")
                    .dir(Direction::Rtl)
                    .font(style)
                    .color(Color::WHITE),
            )
            .child(
                rich(ARB, vec![Span::new(arb_mid, ARB.len()).color(ACCENT).underline(ACCENT)])
                    .key("arb")
                    .dir(Direction::Rtl)
                    .font(style)
                    .color(Color::WHITE),
            )
            .child(
                el().absolute(100.0, 140.0).size(240.0, 32.0).clip_x().child(
                    text(CLIP)
                        .spans([Span::new(6, CLIP.len()).color(ACCENT).underline(ACCENT)])
                        .key("clipped")
                        .absolute(-80.0, 0.0)
                        .font(style)
                        .color(Color::WHITE),
                ),
            )
    }

    let mut rt = Runtime::new((), view, (420.0, 220.0), Env::new(true, 1.0));
    let out = rt.frame_snapshot(0.0);
    let snap = &out.snapshot;
    assert_balanced(snap);
    assert_eq!(rt.core().text.atlas.rasterized(), 0);

    // 1) Ligatures ("ffi" / "fl") stay intact without shifting downstream GlyphRun boundaries.
    let lig = runs_for(snap, "lig");
    let lig_texts: Vec<&str> = lig.iter().map(|r| run_text(r)).collect();
    assert_eq!(lig_texts, vec!["office ", "workflow"]);
    assert!(approx_color(lig[0].color, Color::WHITE, 1e-4));
    assert!(approx_color(lig[1].color, ACCENT, 1e-4));
    assert!(lig[1].baseline_origin[0] > lig[0].baseline_origin[0]);
    assert_disjoint_full_coverage(&lig, LIG.len());

    // 2) Single-run RTL Hebrew split across a brush-changing span emits strictly disjoint slices.
    let heb = runs_for(snap, "heb");
    assert_eq!(heb.len(), 2, "expected 2 split RTL runs, got {heb:?}");
    assert!(heb.iter().all(|r| r.rtl));
    assert_disjoint_full_coverage(&heb, HEB.len());
    assert!(heb.iter().any(|r| {
        run_text(r) == "עולם"
            && approx_color(r.color, ACCENT, 1e-4)
            && r.underline == Some(DecorationStyle::Solid)
    }));
    assert!(heb.iter().any(|r| {
        run_text(r) == "שלום" && approx_color(r.color, Color::WHITE, 1e-4) && r.underline.is_none()
    }));

    // 3) Single-run RTL Arabic with lam-alef ligature ("لا") split across a styled span emits
    //    strictly disjoint slices.
    let arb = runs_for(snap, "arb");
    assert_eq!(arb.len(), 2, "expected 2 split Arabic runs, got {arb:?}");
    assert!(arb.iter().all(|r| r.rtl));
    assert_disjoint_full_coverage(&arb, ARB.len());
    assert!(arb.iter().any(|r| {
        run_text(r) == "مرحبا"
            && approx_color(r.color, ACCENT, 1e-4)
            && r.underline == Some(DecorationStyle::Solid)
    }));
    assert!(arb.iter().any(|r| {
        run_text(r) == "لا" && approx_color(r.color, Color::WHITE, 1e-4) && r.underline.is_none()
    }));

    // 4) When an earlier GlyphRun in a split Run is horizontally clipped out, the visible
    //    subsequent GlyphRun still slices its own clusters (never the clipped prefix's clusters).
    let clipped = runs_for(snap, "clipped");
    assert_eq!(clipped.len(), 1, "only the visible tail GlyphRun should emit: {clipped:?}");
    assert_eq!(run_text(clipped[0]), "abcdefghijklmnopqrstuvwxyz0123456789");
    assert!(approx_color(clipped[0].color, ACCENT, 1e-4));
    assert_eq!(clipped[0].underline, Some(DecorationStyle::Solid));
}

#[test]
fn span_boundary_inside_ligature_keeps_atom_color_and_single_run() {
    // Inter's default prose `calt` lookup ligates `"->"` (bytes 1..3 in `"a->b"`) into a single
    // shaped arrow glyph spanning two visual clusters (`'-'` + ligature continuation `'>'`).
    const ARROW: &str = "a->b";

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col().size(400.0, 160.0)
            .child(
                text(ARROW)
                    .spans([Span::new(2, ARROW.len()).color(ACCENT)])
                    .key("lig_tail_color")
                    .font(style)
                    .color(Color::WHITE),
            )
            .child(
                text(ARROW)
                    .spans([Span::new(0, 2).color(ACCENT)])
                    .key("lig_head_color")
                    .font(style)
                    .color(Color::WHITE),
            )
            .child(
                rich(ARROW, vec![Span::new(2, ARROW.len()).color(ACCENT).underline(ACCENT)])
                    .key("lig_tail_underline")
                    .font(style)
                    .color(Color::WHITE),
            )
    }

    let ts = crate::text::TextSystem::new(&[INTER], ("Inter", "Inter"));
    let mut rt = Runtime::with_text((), view, (400.0, 160.0), Env::new(true, 1.0), ts);
    let out = rt.frame_snapshot(0.0);
    let snap = &out.snapshot;
    assert_balanced(snap);
    assert_eq!(rt.core().text.atlas.rasterized(), 0);

    // Confirm the fixture genuinely shaped `"->"` as a single ligature atom so the assertions
    // below exercise a real mid-ligature span boundary rather than two unligated glyphs.
    for key in ["lig_tail_color", "lig_head_color", "lig_tail_underline"] {
        let layout = rt
            .core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some(key))
            .expect("ligature node by key")
            .text_layout()
            .expect("ligature text layout")
            .single()
            .expect("single layout");
        let mut has_lig_cont = false;
        for line in layout.lines() {
            for run in line.runs() {
                if run.visual_clusters().any(|cl| cl.is_ligature_continuation()) {
                    has_lig_cont = true;
                }
            }
        }
        assert!(has_lig_cont, "fixture {key:?} must ligate \"->\" into a single visual atom");
    }

    // 1) Color-only span starting at byte 2 (second half of `"->"`) leaves the whole `"->"`
    //    ligature in the atom's first-byte color (WHITE), matching GPU rendering, and only
    //    switches to ACCENT at `'b'`.
    let tail = runs_for(snap, "lig_tail_color");
    let tail_texts: Vec<&str> = tail.iter().map(|r| run_text(r)).collect();
    assert_eq!(tail_texts, vec!["a->", "b"]);
    assert!(approx_color(tail[0].color, Color::WHITE, 1e-4));
    assert!(approx_color(tail[1].color, ACCENT, 1e-4));
    assert_disjoint_full_coverage(&tail, ARROW.len());

    // 2) Color-only span ending at byte 2 (first half of `"->"`) colors the entire `"->"`
    //    ligature ACCENT (from its first byte `1`), then returns to WHITE at `'b'`.
    let head = runs_for(snap, "lig_head_color");
    let head_texts: Vec<&str> = head.iter().map(|r| run_text(r)).collect();
    assert_eq!(head_texts, vec!["a->", "b"]);
    assert!(approx_color(head[0].color, ACCENT, 1e-4));
    assert!(approx_color(head[1].color, Color::WHITE, 1e-4));
    assert_disjoint_full_coverage(&head, ARROW.len());

    // 3) Brush-splitting underline span starting at byte 2 keeps the whole `"->"` atom inside
    //    the un-underlined WHITE run and emits `'b'` in the underlined ACCENT run.
    let ul = runs_for(snap, "lig_tail_underline");
    let ul_texts: Vec<&str> = ul.iter().map(|r| run_text(r)).collect();
    assert_eq!(ul_texts, vec!["a->", "b"]);
    assert!(approx_color(ul[0].color, Color::WHITE, 1e-4));
    assert_eq!(ul[0].underline, None);
    assert!(approx_color(ul[1].color, ACCENT, 1e-4));
    assert_eq!(ul[1].underline, Some(DecorationStyle::Solid));
    assert_disjoint_full_coverage(&ul, ARROW.len());
}

#[test]
fn snapshot_paint_only_and_bold_underline_and_rtl_multi_span() {
    const HEB: &str = "שלוםעולם";
    let heb_mid = "שלום".len();

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        let mid = "שלום".len();
        col().size(400.0, 200.0)
            .child(
                text("0123456789")
                    .spans([Span::new(0, 10).bold(), Span::new(2, 6).underline(ACCENT)])
                    .key("bold_ul")
                    .font(style)
                    .color(Color::WHITE),
            )
            .child(
                text("0123456789")
                    .spans([Span::new(0, 10).underline(ACCENT), Span::new(2, 6).bold()])
                    .key("ul_bold")
                    .font(style)
                    .color(Color::WHITE),
            )
            .child(
                text("alpha beta")
                    .spans([Span::new(0, 5).bg(BG, 2.0), Span::new(6, 10).underline(ACCENT)])
                    .key("paint_only")
                    .font(style)
                    .color(Color::WHITE),
            )
            .child(
                text(HEB)
                    .spans([Span::new(0, mid).bg(BG, 2.0), Span::new(mid, HEB.len()).underline(ACCENT)])
                    .key("rtl_multi")
                    .dir(Direction::Rtl)
                    .font(style)
                    .color(Color::WHITE),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    let out = rt.frame_snapshot(0.0);
    let snap = &out.snapshot;
    assert_balanced(snap);

    let bu = runs_for(snap, "bold_ul");
    assert_eq!(bu.iter().map(|r| (run_text(r), r.style.weight, r.underline)).collect::<Vec<_>>(), vec![
        ("01", 600.0, None),
        ("2345", 600.0, Some(DecorationStyle::Solid)),
        ("6789", 600.0, None),
    ]);

    let ub = runs_for(snap, "ul_bold");
    assert_eq!(ub.iter().map(|r| (run_text(r), r.style.weight, r.underline)).collect::<Vec<_>>(), vec![
        ("01", 400.0, Some(DecorationStyle::Solid)),
        ("2345", 600.0, Some(DecorationStyle::Solid)),
        ("6789", 400.0, Some(DecorationStyle::Solid)),
    ]);

    let po = runs_for(snap, "paint_only");
    assert_eq!(po.iter().map(|r| (run_text(r), r.underline)).collect::<Vec<_>>(), vec![
        ("alpha ", None),
        ("beta", Some(DecorationStyle::Solid)),
    ]);

    let rm = runs_for(snap, "rtl_multi");
    assert_eq!(rm.len(), 2);
    assert!(rm.iter().all(|r| r.rtl));
    assert_disjoint_full_coverage(&rm, HEB.len());
    assert!(rm.iter().any(|r| run_text(r) == &HEB[..heb_mid] && r.underline.is_none()));
    assert!(rm.iter().any(|r| run_text(r) == &HEB[heb_mid..] && r.underline == Some(DecorationStyle::Solid)));
}
