#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::rc::Rc;

use super::*;
use crate::present::{PopulatedRange, RetainedLayerId, RetainedLayerSpec, ScrollConfig};
use crate::{
    Color, Cx, El, Env, Ime, PaintCommand, Runtime, ScrollSpec, TextEdit, TextStyle, Tx, col, el,
    text, text_input,
};

const INTER: &[u8] = include_bytes!("../../assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../assets/IBMPlexMono-Regular.ttf");

fn make_lines(count: usize) -> String {
    (0..count)
        .map(|i| format!("line {i:04} ok"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn embedded_text_system() -> crate::text::TextSystem {
    crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

/// Commits the initial view, presents the scene, and runs a direct paint pass without invoking
/// the 1.5 ms background `fill_text()` timer so synchronous prepaint assertions are 100%
/// timing-independent across fast and slow CPUs.
fn init_without_bg_fill<S: 'static>(rt: &mut Runtime<S>) {
    rt.commit(&Tx::default());
    let _ = rt.core_mut().scene.frame();
    let _ = rt.core_mut().step_scroll(0.0);
    rt.core_mut().paint.keep.or_insert().off_once = true;
    rt.build();
}

/// Jumps `scroll_key` to `target` (verifying it is within scrollable bounds) and paints directly
/// via `build()` without running the 1.5 ms background `fill_text()` pass.
fn jump_and_paint<S: 'static>(rt: &mut Runtime<S>, scroll_key: &str, target: f64) -> f64 {
    let sid = scroll_id(rt, scroll_key);
    let st = rt.core_mut().scroll.scrolls.get_mut(&sid).unwrap();
    assert!(
        st.max > 0.0,
        "scrollable viewport `{scroll_key}` must have non-zero scrollable extent (max={})",
        st.max
    );
    let clamped = target.clamp(0.0, st.max);
    assert!(
        (clamped - target).abs() <= 1.0,
        "target offset {target} exceeded scrollable max {}",
        st.max
    );
    st.offset = target;
    rt.core_mut().paint.keep.or_insert().off_once = true;
    rt.build();
    rt.core().scroll.scrolls[&sid].offset
}

fn editor_id<S: 'static>(rt: &Runtime<S>, key: &str) -> NodeId {
    rt.core()
        .tree
        .nodes
        .iter()
        .find(|n| n.named(key))
        .expect("named editor node")
        .id
}

fn editor_layout<S: 'static>(rt: &Runtime<S>, key: &str) -> Rc<crate::text::ParagraphLayout> {
    let node = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.named(key))
        .expect("named editor node");
    let Some(crate::text::TextLayout::Paragraphs(p)) = node.text_layout() else {
        panic!("expected ParagraphLayout for {key}");
    };
    p.clone()
}

fn editor_ptr_id<S: 'static>(
    rt: &Runtime<S>,
    key: &str,
) -> (*const crate::text::ParagraphLayout, std::num::NonZeroU64) {
    let node = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.named(key))
        .expect("named editor node");
    let Some(crate::text::TextLayout::Paragraphs(p)) = node.text_layout() else {
        panic!("expected ParagraphLayout for {key}");
    };
    (Rc::as_ptr(p), p.id())
}

fn shaped_count<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    editor_layout(rt, key)
        .paragraphs
        .iter()
        .filter(|q| q.is_shaped())
        .count()
}

fn is_line_shaped<S: 'static>(rt: &Runtime<S>, key: &str, target_line: usize) -> bool {
    let p = editor_layout(rt, key);
    let mut line_no = 0usize;
    for q in p.paragraphs.iter() {
        let next = line_no + q.lines as usize;
        if target_line >= line_no && target_line < next {
            return q.is_shaped();
        }
        line_no = next;
    }
    false
}

fn scroll_id<S: 'static>(rt: &Runtime<S>, key: &str) -> NodeId {
    rt.core()
        .tree
        .nodes
        .iter()
        .find(|n| n.named(key))
        .expect("named scroll node")
        .id
}

fn glyph_quads(instances: &[Instance]) -> Vec<([u32; 4], [u32; 4], [u32; 4])> {
    instances
        .iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Glyph))
        .map(|i| {
            (
                i.rect.map(f32::to_bits),
                i.uv.map(f32::to_bits),
                i.clip.map(f32::to_bits),
            )
        })
        .collect()
}

/// Verifies that `scroll_key` sits at `target_offset` (`<= 1.0 pt`), that every paragraph covering
/// the core visible viewport band is individually shaped, and that `paint.text_rows` covers that
/// band whenever waiting paragraphs remain. Returns the 0-based visible source line indices.
fn assert_visible_rows_shaped_at<S: 'static>(
    rt: &Runtime<S>,
    scroll_key: &str,
    editor_key: &str,
    target_offset: f64,
    scale: f32,
    viewport_h: f32,
    label: &str,
) -> Vec<usize> {
    let sid = scroll_id(rt, scroll_key);
    let actual = rt.core().scroll.scrolls[&sid].offset;
    assert!(
        (actual - target_offset).abs() <= 1.0,
        "{label}: actual scroll offset {actual} != requested {target_offset}"
    );
    let eid = editor_id(rt, editor_key);
    let p = editor_layout(rt, editor_key);
    let target_y_px = target_offset as f32 * scale;
    let band_lo = target_y_px + 20.0 * scale;
    let band_hi = target_y_px + (viewport_h - 20.0) * scale;
    let mut visible_indices = Vec::new();
    let mut line_no = 0usize;
    for q in p.resolved_paragraphs() {
        if q.y + q.height > band_lo && q.y < band_hi {
            assert!(
                q.is_shaped(),
                "{label}: visible paragraph at line {line_no} (y={}..{}, band={band_lo}..{band_hi}) must be shaped",
                q.y,
                q.y + q.height
            );
            assert_eq!(
                q.lines, 1,
                "{label}: visible shaped paragraph at line {line_no} must be unpacked (lines=1)"
            );
            visible_indices.push(line_no);
        }
        line_no += q.lines as usize;
    }
    assert!(
        !visible_indices.is_empty(),
        "{label}: expected shaped visible paragraphs in band {band_lo}..{band_hi}"
    );
    if p.waiting() {
        let rows = rt
            .core()
            .paint
            .text_rows
            .get(&eid)
            .copied()
            .unwrap_or_else(|| panic!("{label}: waiting editor must record paint.text_rows"));
        assert!(
            rows.0 <= band_lo && rows.1 >= band_hi,
            "{label}: paint.text_rows ({rows:?}) must cover visible band ({band_lo}..{band_hi})"
        );
    }
    visible_indices
}

#[test]
fn multiline_editor_scroll_jumps_emit_complete_first_frame_glyphs_across_scales() {
    struct EditorState {
        edit: TextEdit,
    }
    fn view(s: &EditorState, _: &mut Cx<EditorState>) -> El {
        col()
            .key("scroll")
            .size(320.0, 200.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(
                text_input(&s.edit, TextStyle::new(13.0, 400.0).mono().lh(18.0))
                    .key("editor")
                    .w(300.0)
                    .wrap()
                    .on_edit(|s: &mut EditorState| &mut s.edit),
            )
    }

    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let body = make_lines(4_096);

    for scale in [1.0_f32, 1.25_f32, 2.0_f32] {
        let mut rt = Runtime::with_text(
            EditorState {
                edit: TextEdit::new(body.clone()),
            },
            view,
            (320.0, 200.0),
            Env::new(true, scale),
            embedded_text_system(),
        );
        init_without_bg_fill(&mut rt);
        let top_glyphs = glyph_quads(&rt.instances);
        assert!(
            !top_glyphs.is_empty(),
            "scale={scale}: frame 0 must emit visible top glyphs"
        );
        let top_vis = assert_visible_rows_shaped_at(
            &rt,
            "scroll",
            "editor",
            0.0,
            scale,
            200.0,
            "top-initial",
        );
        assert!(
            *top_vis.first().unwrap() < 10,
            "scale={scale}: initial top lines must start near line 0 (got {top_vis:?})"
        );
        assert!(
            editor_layout(&rt, "editor").waiting(),
            "scale={scale}: 4,096-line editor must keep distant lines waiting on frame 0"
        );
        assert!(
            shaped_count(&rt, "editor") < 80,
            "scale={scale}: synchronous initial paint must stay bounded"
        );

        // 1. Forward jump deep into the waiting interior (`28_000.0`): first jump paint must emit
        //    complete visible glyphs matching the settled viewport byte-for-byte while distant lines
        //    remain waiting.
        assert!(
            !is_line_shaped(&rt, "editor", 1_555),
            "scale={scale}: forward jump target must start unshaped"
        );
        jump_and_paint(&mut rt, "scroll", 28_000.0);
        let fwd_vis = assert_visible_rows_shaped_at(
            &rt,
            "scroll",
            "editor",
            28_000.0,
            scale,
            200.0,
            "forward-jump",
        );
        assert!(
            fwd_vis.iter().all(|&l| (1_400..=1_650).contains(&l)),
            "scale={scale}: forward jump visible lines out of expected band: {fwd_vis:?}"
        );
        let fwd_first = glyph_quads(&rt.instances);
        assert!(
            !fwd_first.is_empty(),
            "scale={scale}: forward jump frame 1 must not paint empty"
        );
        assert!(
            editor_layout(&rt, "editor").waiting(),
            "scale={scale}: forward jump must preserve waiting offscreen lines"
        );
        assert!(
            shaped_count(&rt, "editor") < 120,
            "scale={scale}: forward jump prepaint must shape only visible rows"
        );
        rt.core_mut().fill_text_near();
        rt.core_mut().paint.keep.or_insert().off_once = true;
        rt.build();
        let fwd_settled = glyph_quads(&rt.instances);
        assert_eq!(
            fwd_first, fwd_settled,
            "scale={scale}: forward jump first-frame glyphs must match settled viewport byte-for-byte"
        );

        // 2. Reverse jump (`14_000.0`) into another waiting region: identical first-frame parity.
        assert!(
            !is_line_shaped(&rt, "editor", 777),
            "scale={scale}: reverse jump target must start unshaped"
        );
        jump_and_paint(&mut rt, "scroll", 14_000.0);
        let rev_vis = assert_visible_rows_shaped_at(
            &rt,
            "scroll",
            "editor",
            14_000.0,
            scale,
            200.0,
            "reverse-jump",
        );
        assert!(
            rev_vis.iter().all(|&l| (700..=850).contains(&l)),
            "scale={scale}: reverse jump visible lines out of expected band: {rev_vis:?}"
        );
        let rev_first = glyph_quads(&rt.instances);
        assert!(
            !rev_first.is_empty(),
            "scale={scale}: reverse jump frame 1 must not paint empty"
        );
        assert!(
            editor_layout(&rt, "editor").waiting(),
            "scale={scale}: reverse jump must preserve waiting offscreen lines"
        );
        rt.core_mut().fill_text_near();
        rt.core_mut().paint.keep.or_insert().off_once = true;
        rt.build();
        let rev_settled = glyph_quads(&rt.instances);
        assert_eq!(
            rev_first, rev_settled,
            "scale={scale}: reverse jump first-frame glyphs must match settled viewport byte-for-byte"
        );

        // 3. Semantic snapshot jump (`21_000.0`): `frame_snapshot()` must emit `PaintCommand::Text`
        //    runs matching the jumped source lines (not stale top lines).
        assert!(
            !is_line_shaped(&rt, "editor", 1_166),
            "scale={scale}: snapshot jump target must start unshaped"
        );
        let sid = scroll_id(&rt, "scroll");
        rt.core_mut().scroll.scrolls.get_mut(&sid).unwrap().offset = 21_000.0;
        let snap = rt.frame_snapshot(1.0 / 60.0);
        let snap_vis = assert_visible_rows_shaped_at(
            &rt,
            "scroll",
            "editor",
            21_000.0,
            scale,
            200.0,
            "snapshot-jump",
        );
        assert!(
            snap_vis.iter().all(|&l| (1_050..=1_250).contains(&l)),
            "scale={scale}: snapshot jump visible lines out of expected band: {snap_vis:?}"
        );
        let snap_texts: Vec<&str> = snap
            .snapshot
            .commands
            .iter()
            .filter_map(|cmd| match cmd {
                PaintCommand::Text(run) if run.key.as_deref() == Some("editor") => {
                    Some(&run.display[run.bytes.clone()])
                }
                _ => None,
            })
            .collect();
        let snap_concat = snap_texts.concat();
        let expected_line = format!("line {:04} ok", snap_vis[snap_vis.len() / 2]);
        assert!(
            snap_concat.contains(&expected_line),
            "scale={scale}: frame_snapshot at 21_000.0 must emit jumped line {expected_line:?}, got {snap_texts:?}"
        );
        assert!(
            !snap_concat.contains("line 0000 ok"),
            "scale={scale}: frame_snapshot at 21_000.0 must not emit stale top line 0000"
        );

        // 4. Return to top (`0.0`): already shaped on frame 0, so repainting performs zero extra
        //    shaping and restores identical top glyphs.
        let shaped_before = shaped_count(&rt, "editor");
        let gen_before = rt.core().tree.text_fill_gen;
        jump_and_paint(&mut rt, "scroll", 0.0);
        let top_ret = assert_visible_rows_shaped_at(
            &rt,
            "scroll",
            "editor",
            0.0,
            scale,
            200.0,
            "return-to-top",
        );
        assert_eq!(top_ret, top_vis);
        assert_eq!(
            shaped_count(&rt, "editor"),
            shaped_before,
            "scale={scale}: returning to already-shaped top must perform zero extra shaping"
        );
        assert_eq!(
            rt.core().tree.text_fill_gen,
            gen_before,
            "scale={scale}: returning to already-shaped top must not advance text_fill_gen"
        );
        assert_eq!(
            glyph_quads(&rt.instances),
            top_glyphs,
            "scale={scale}: returning to top must match initial top glyphs byte-for-byte"
        );
    }
}

#[test]
fn collapsed_and_unclipped_transforms_do_not_trigger_unbounded_synchronous_editor_fill() {
    struct EditorState {
        edit: TextEdit,
    }
    fn collapsed_view(s: &EditorState, _: &mut Cx<EditorState>) -> El {
        col()
            .key("scroll")
            .size(320.0, 200.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(
                text_input(&s.edit, TextStyle::new(13.0, 400.0).mono().lh(18.0))
                    .key("editor")
                    .w(300.0)
                    .wrap()
                    .scale(0.0),
            )
    }
    fn unclipped_rotated_view(s: &EditorState, _: &mut Cx<EditorState>) -> El {
        col().size(320.0, 200.0).child(
            text_input(&s.edit, TextStyle::new(13.0, 400.0).mono().lh(18.0))
                .key("editor")
                .w(300.0)
                .wrap()
                .rotate(0.1),
        )
    }

    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let body = make_lines(4_096);

    // 1. Collapsed `El::scale(0.0)` produces non-finite `rows` (`tk <= 1e-4`): must stay bounded.
    let mut rt_collapsed = Runtime::with_text(
        EditorState {
            edit: TextEdit::new(body.clone()),
        },
        collapsed_view,
        (320.0, 200.0),
        Env::new(true, 1.0),
        embedded_text_system(),
    );
    init_without_bg_fill(&mut rt_collapsed);
    let shaped_before = shaped_count(&rt_collapsed, "editor");
    assert!(
        editor_layout(&rt_collapsed, "editor").waiting() && shaped_before < 64,
        "scale(0.0) editor must keep waiting paragraphs unshaped (shaped={shaped_before})"
    );
    let gen_before = rt_collapsed.core().tree.text_fill_gen;
    jump_and_paint(&mut rt_collapsed, "scroll", 28_000.0);
    assert_eq!(
        shaped_count(&rt_collapsed, "editor"),
        shaped_before,
        "scale(0.0) repaint must not synchronously shape waiting paragraphs"
    );
    assert_eq!(rt_collapsed.core().tree.text_fill_gen, gen_before);
    assert!(editor_layout(&rt_collapsed, "editor").waiting());

    // 2. Unclipped `El::rotate(0.1)` yields `NO_CLIP` vertical `shown`: must reject synchronous fill.
    let mut rt_rotated = Runtime::with_text(
        EditorState {
            edit: TextEdit::new(body),
        },
        unclipped_rotated_view,
        (320.0, 200.0),
        Env::new(true, 1.0),
        embedded_text_system(),
    );
    init_without_bg_fill(&mut rt_rotated);
    let shaped_rot = shaped_count(&rt_rotated, "editor");
    assert!(
        editor_layout(&rt_rotated, "editor").waiting() && shaped_rot < 64,
        "unclipped rotate(0.1) editor must keep waiting paragraphs unshaped (shaped={shaped_rot})"
    );
    let gen_rot = rt_rotated.core().tree.text_fill_gen;
    rt_rotated.core_mut().paint.keep.or_insert().off_once = true;
    rt_rotated.build();
    assert_eq!(
        shaped_count(&rt_rotated, "editor"),
        shaped_rot,
        "unclipped rotate(0.1) repaint must not synchronously shape unbounded paragraphs"
    );
    assert_eq!(rt_rotated.core().tree.text_fill_gen, gen_rot);
    assert!(editor_layout(&rt_rotated, "editor").waiting());
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn retained_layer_editor_fills_visible_viewport_while_preserving_partial_coverage() {
    struct DraftState {
        edit: TextEdit,
    }
    const LAYER_ID: RetainedLayerId = RetainedLayerId(7_235);
    fn view(s: &DraftState, _: &mut Cx<DraftState>) -> El {
        let spec = RetainedLayerSpec::new(LAYER_ID).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 14_400.0),
            0.0,
        ));
        el().w_full().h_full().fill(Color::BLACK).child(
            col()
                .key("scroller")
                .absolute(10.0, 10.0)
                .size(220.0, 120.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    text_input(&s.edit, TextStyle::new(13.0, 400.0).mono().lh(18.0))
                        .key("editor")
                        .w_full()
                        .wrap(),
                )
                .retained_layer(spec),
        )
    }

    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut rt = Runtime::with_text(
        DraftState {
            edit: TextEdit::new(make_lines(800)),
        },
        view,
        (260.0, 180.0),
        Env::new(true, 1.0),
        embedded_text_system(),
    );
    init_without_bg_fill(&mut rt);
    assert!(
        editor_layout(&rt, "editor").waiting(),
        "800-line retained editor must leave offscreen paragraphs waiting on frame 0"
    );
    assert!(
        !is_line_shaped(&rt, "editor", 402),
        "mid-document target in retained layer must start unshaped"
    );

    // Jump into the middle of the retained layer without invoking 1.5 ms background fill: on-screen
    // rows must shape and emit glyphs on jump frame 1 while offscreen overscan stays waiting.
    jump_and_paint(&mut rt, "scroller", 7_200.0);
    let ret_vis = assert_visible_rows_shaped_at(
        &rt,
        "scroller",
        "editor",
        7_200.0,
        1.0,
        120.0,
        "retained-jump",
    );
    assert!(
        ret_vis.iter().all(|&l| (380..=430).contains(&l)),
        "retained layer jump visible lines out of expected band: {ret_vis:?}"
    );

    let content = rt
        .present_layer_content(LAYER_ID)
        .expect("retained layer content after scroll jump");
    assert!(
        !glyph_quads(&content.instances).is_empty(),
        "retained layer editor jump frame 1 must emit visible glyphs"
    );
    assert!(
        editor_layout(&rt, "editor").waiting(),
        "retained layer jump must keep offscreen overscan waiting"
    );
    let shaped = shaped_count(&rt, "editor");
    assert!(
        shaped < 120,
        "retained layer jump must keep synchronous fill strictly bounded to viewport (shaped={shaped})"
    );
    let cov = content.painted_coverage;
    assert!(
        cov.culled_any,
        "offscreen waiting paragraphs in retained layer must keep culled_any=true"
    );
    let span = cov.painted_interval.max_y - cov.painted_interval.min_y;
    assert!(
        span < 2_000.0 && cov.painted_interval.max_y < 14_000.0,
        "retained layer painted_interval must stay bounded around visible viewport: {:?}",
        cov.painted_interval
    );
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn retained_layer_readonly_by_line_clamps_fill_to_viewport_and_keeps_partial_coverage() {
    struct CodeState {
        body: String,
    }
    const LAYER_ID: RetainedLayerId = RetainedLayerId(7_236);
    fn view(s: &CodeState, _: &mut Cx<CodeState>) -> El {
        let spec = RetainedLayerSpec::new(LAYER_ID).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 14_400.0),
            0.0,
        ));
        el().w_full()
            .h_full()
            .fill(Color::BLACK)
            .child(
                col()
                    .key("scroller")
                    .absolute(10.0, 10.0)
                    .size(220.0, 120.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(
                        text(s.body.as_str())
                            .key("code")
                            .font(TextStyle::new(13.0, 400.0).mono().lh(18.0))
                            .color(Color::WHITE)
                            .w_full()
                            .wrap_anywhere()
                            .by_line(),
                    )
                    .retained_layer(spec),
            )
            .child(
                text("a\nb\nc")
                    .key("clamped")
                    .absolute(0.0, 140.0)
                    .font(TextStyle::new(13.0, 400.0).mono().lh(18.0))
                    .w(200.0)
                    .wrap_anywhere()
                    .by_line()
                    .max_lines(2),
            )
    }

    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut rt = Runtime::with_text(
        CodeState {
            body: make_lines(800),
        },
        view,
        (260.0, 180.0),
        Env::new(true, 1.0),
        embedded_text_system(),
    );
    init_without_bg_fill(&mut rt);

    let clamped = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.named("clamped"))
        .expect("clamped node");
    assert!(
        !clamped.text().expect("clamped text").by_paragraph(false),
        "max_lines must bypass read-only by_line ParagraphLayout deferral"
    );

    assert!(
        editor_layout(&rt, "code").waiting(),
        "800-line retained by_line block must leave offscreen paragraphs waiting on frame 0"
    );
    assert!(is_line_shaped(&rt, "code", 0) && is_line_shaped(&rt, "code", 5));
    // Line 50 sits at y = 900 pt, inside the 1,024 pt retained capture overscan window.
    assert!(
        !is_line_shaped(&rt, "code", 50),
        "overscan line inside retained capture must stay unshaped on synchronous frame 0"
    );
    let shaped0 = shaped_count(&rt, "code");
    assert!(
        shaped0 < 32,
        "synchronous frame 0 fill must stay clamped to viewport (shaped={shaped0})"
    );
    assert!(
        rt.core().text_fill_due(),
        "unshaped overscan lines must schedule incremental fill_text"
    );

    let content0 = rt
        .present_layer_content(LAYER_ID)
        .expect("retained layer content on frame 0");
    assert!(!glyph_quads(&content0.instances).is_empty());
    let cov0 = content0.painted_coverage;
    assert!(
        cov0.culled_any && cov0.painted_interval.max_y < 400.0,
        "proven_interval must stop before unshaped overscan lines: {cov0:?}"
    );

    jump_and_paint(&mut rt, "scroller", 7_200.0);
    let vis = assert_visible_rows_shaped_at(
        &rt,
        "scroller",
        "code",
        7_200.0,
        1.0,
        120.0,
        "retained-by-line-jump",
    );
    assert!(vis.iter().all(|&l| (380..=430).contains(&l)));
    assert!(!is_line_shaped(&rt, "code", 350));
    assert!(!is_line_shaped(&rt, "code", 450));
    let shaped1 = shaped_count(&rt, "code");
    assert!(
        shaped1 < 64,
        "jump fill must stay clamped to viewport (shaped={shaped1})"
    );
    let content1 = rt
        .present_layer_content(LAYER_ID)
        .expect("retained layer content after jump");
    assert!(!glyph_quads(&content1.instances).is_empty());
    let cov1 = content1.painted_coverage;
    assert!(
        cov1.culled_any && cov1.painted_interval.max_y - cov1.painted_interval.min_y < 600.0,
        "proven_interval after jump must stop before unshaped overscan lines: {cov1:?}"
    );
}

#[test] #[ignore = "PoseOnly subsystem removed in EG1-PR8a-1; follow-up cleanup in PR 8a-2"]
fn non_scroll_retained_layer_readonly_by_line_stays_unclamped() {
    struct DrawerState {
        body: String,
    }
    const LAYER_ID: RetainedLayerId = RetainedLayerId(7_237);
    fn view(s: &DrawerState, _: &mut Cx<DrawerState>) -> El {
        // Non-scroll retained layer (`fixed_viewport_box == false`): `record_captured_text_coverage`
        // skips it and `clip` resets to `NO_CLIP`, so off-viewport rows must stay unclamped.
        el().w_full().h_full().fill(Color::BLACK).child(
            col()
                .key("drawer")
                .absolute(10.0, 10.0)
                .w(220.0)
                .child(
                    text(s.body.as_str())
                        .key("code")
                        .font(TextStyle::new(13.0, 400.0).mono().lh(18.0))
                        .color(Color::WHITE)
                        .w_full()
                        .wrap_anywhere()
                        .by_line(),
                )
                .retained_layer(RetainedLayerSpec::new(LAYER_ID)),
        )
    }

    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut rt = Runtime::with_text(
        DrawerState {
            body: make_lines(40),
        },
        view,
        (260.0, 180.0),
        Env::new(true, 1.0),
        embedded_text_system(),
    );
    init_without_bg_fill(&mut rt);

    // Line 35 sits at y = 640 pt, well past the 180 pt window viewport; non-scroll capture must
    // synchronously shape every line so translated/non-scroll layers never capture blank rows.
    assert!(
        !editor_layout(&rt, "code").waiting(),
        "non-scroll retained by_line block must not leave waiting lines"
    );
    assert_eq!(shaped_count(&rt, "code"), 40);
    assert!(is_line_shaped(&rt, "code", 35));
}

#[test]
fn editor_jump_preserves_inplace_rc_cow_snapshot_ime_edit_and_settles_to_idle() {
    struct EditorState {
        edit: TextEdit,
    }
    fn view(s: &EditorState, _: &mut Cx<EditorState>) -> El {
        col()
            .key("scroll")
            .size(300.0, 100.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(
                text_input(&s.edit, TextStyle::new(13.0, 400.0).mono().lh(18.0))
                    .key("editor")
                    .w(280.0)
                    .wrap()
                    .on_edit(|s: &mut EditorState| &mut s.edit),
            )
    }

    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut rt = Runtime::with_text(
        EditorState {
            edit: TextEdit::new(make_lines(600)),
        },
        view,
        (300.0, 100.0),
        Env::new(true, 1.0),
        embedded_text_system(),
    );
    init_without_bg_fill(&mut rt);
    assert!(editor_layout(&rt, "editor").waiting());

    // 1. Sole-owner in-place `Rc::as_ptr` reuse on scroll jump (isolated from background fill).
    assert!(!is_line_shaped(&rt, "editor", 446));
    let (ptr0, id0) = editor_ptr_id(&rt, "editor");
    let shaped0 = shaped_count(&rt, "editor");
    jump_and_paint(&mut rt, "scroll", 8_000.0);
    let (ptr1, id1) = editor_ptr_id(&rt, "editor");
    assert_eq!(
        ptr1, ptr0,
        "sole-owner prepaint fill must mutate ParagraphLayout in place"
    );
    assert!(id1 > id0, "in-place prepaint fill must advance ParagraphLayoutId");
    assert!(shaped_count(&rt, "editor") > shaped0);
    assert!(!glyph_quads(&rt.instances).is_empty());
    let _ = assert_visible_rows_shaped_at(
        &rt,
        "scroll",
        "editor",
        8_000.0,
        1.0,
        100.0,
        "inplace-jump",
    );

    // 2. Held external `Rc<ParagraphLayout>` triggers CoW and keeps the snapshot immutable.
    assert!(!is_line_shaped(&rt, "editor", 302));
    let held = editor_layout(&rt, "editor");
    let held_ptr = Rc::as_ptr(&held);
    let held_id = held.id();
    let held_shaped = held.paragraphs.iter().filter(|q| q.is_shaped()).count();
    jump_and_paint(&mut rt, "scroll", 5_400.0);
    let (ptr2, id2) = editor_ptr_id(&rt, "editor");
    assert_ne!(
        ptr2, held_ptr,
        "held Rc<ParagraphLayout> must trigger copy-on-write during prepaint fill"
    );
    assert!(id2 > held_id);
    assert!(shaped_count(&rt, "editor") > held_shaped);
    assert_eq!(
        held.paragraphs.iter().filter(|q| q.is_shaped()).count(),
        held_shaped,
        "held ParagraphLayout snapshot must remain completely immutable"
    );
    let _ = assert_visible_rows_shaped_at(
        &rt,
        "scroll",
        "editor",
        5_400.0,
        1.0,
        100.0,
        "cow-jump",
    );
    drop(held);

    // 3. Direct `TextEdit::insert` plus `Ime::Preedit` / `Ime::Commit` after jump.
    rt.update(|_, tx| tx.focus("editor", false));
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| {
        s.edit.set_caret(0);
        s.edit.insert("EDITED ");
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.edit.text.starts_with("EDITED "));

    rt.ime(Ime::Preedit("comp".into(), Some((4, 4)), Vec::new()));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.edit.preedit().is_some());

    rt.ime(Ime::Commit("IME ".into()));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.edit.preedit().is_none());
    assert!(rt.state.edit.text.contains("IME "));

    // 4. Drain background shaping to idle: `paint.text_rows` clears and subsequent frame is idle.
    rt.update(|_, tx| tx.blur());
    for _ in 0..2_048 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    assert!(
        !editor_layout(&rt, "editor").waiting(),
        "editor must finish shaping all waiting paragraphs after draining"
    );
    assert!(
        rt.core().paint.text_rows.is_empty(),
        "fully shaped editor must leave paint.text_rows empty"
    );
    assert!(
        !rt.frame(1.0 / 60.0),
        "settled editor must return false (idle) on subsequent frame"
    );
}
