//! End-to-end headless `Runtime` tests for viewport-bounded `text_input` fill (`>= 64 KiB`
//! threshold + `El::viewport_text_fill` override), continuous off-screen eviction and `is_run()`
//! coalescing, zero-churn invariants, separate width-narrow and display-scale (`2.0 -> 1.333`)
//! transitions, and pinning across `trim_unused()` and `rest()`.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::rc::Rc;
use std::time::Duration;

use super::*;
use crate::text::TextHighlight;
use crate::{Color, Cx, El, Env, Ime, Runtime, ScrollSpec, TextEdit, TextStyle, Tx, col, text_input};

const INTER: &[u8] = include_bytes!("../../assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../assets/IBMPlexMono-Regular.ttf");

fn embedded_text() -> crate::text::TextSystem {
    crate::text::TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn make_doc(lines: usize, pad: &str) -> (String, Vec<usize>) {
    let mut out = String::new();
    let mut starts = Vec::with_capacity(lines);
    for i in 0..lines {
        if i > 0 {
            out.push('\n');
        }
        starts.push(out.len());
        out.push_str(&format!("row {i:06} {pad}"));
    }
    (out, starts)
}

fn editor_node<'a, S>(rt: &'a Runtime<S>, key: &str) -> &'a Node {
    rt.core()
        .tree
        .nodes
        .iter()
        .find(|n| n.named(key))
        .unwrap_or_else(|| panic!("missing node `{key}`"))
}

fn editor_layout<S>(rt: &Runtime<S>, key: &str) -> Rc<crate::text::ParagraphLayout> {
    let Some(crate::text::TextLayout::Paragraphs(p)) = editor_node(rt, key).text_layout() else {
        panic!("expected ParagraphLayout on `{key}`");
    };
    Rc::clone(p)
}

fn shaped_count<S>(rt: &Runtime<S>, key: &str) -> usize {
    editor_layout(rt, key).paragraphs.iter().filter(|p| p.is_shaped()).count()
}

fn scroll_to<S: 'static>(rt: &mut Runtime<S>, scroll_key: &str, offset: f64) {
    let sid = editor_node(rt, scroll_key).id;
    let st = rt.core_mut().scroll.scrolls.get_mut(&sid).expect("scroll state");
    st.offset = offset.clamp(0.0, st.max);
    rt.core_mut().paint.keep.or_insert().off_once = true;
    rt.build();
}

fn step_until_fill_idle<S: 'static>(rt: &mut Runtime<S>, max_frames: usize) {
    for _ in 0..max_frames {
        let _animating = rt.frame(1.0 / 60.0);
        if !rt.core().text_fill_due() && !rt.core().text.has_retired_paragraphs() {
            return;
        }
    }
    panic!("text_fill_due / retired paragraphs did not settle within {max_frames} frames");
}

struct EditorApp {
    edit: TextEdit,
    override_fill: Option<bool>,
    highlights: Vec<TextHighlight>,
    editor_w: f32,
}

fn editor_view(s: &EditorApp, _: &mut Cx<EditorApp>) -> El {
    let mut field = text_input(&s.edit, TextStyle::new(13.0, 400.0).mono().lh(18.0))
        .key("editor")
        .w(s.editor_w)
        .wrap()
        .caret_blink(false)
        .on_edit(|st: &mut EditorApp| &mut st.edit);
    if let Some(enabled) = s.override_fill {
        field = field.viewport_text_fill(enabled);
    }
    if !s.highlights.is_empty() {
        field = field.text_highlights(s.highlights.clone());
    }
    col()
        .key("scroll")
        .w_full()
        .h_full()
        .scroll(ScrollSpec { stick_bottom: false })
        .child(field)
}

#[test]
fn auto_64kib_threshold_override_and_struct_sizes() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160);
        assert!(std::mem::size_of::<Node>() <= 104);
        assert_eq!(std::mem::size_of::<crate::el::TextSpec>(), 112);
        assert_eq!(std::mem::size_of::<crate::text::Paragraph>(), 64);
    }

    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let (small_doc, _) = make_doc(500, "small payload text");
    assert!(small_doc.len() < AUTO_VIEWPORT_FILL_MIN_BYTES);
    let (large_doc, _) = make_doc(2_000, "large payload text padding 0123456789");
    assert!(large_doc.len() >= AUTO_VIEWPORT_FILL_MIN_BYTES);

    let run_case = |doc: &str, ov: Option<bool>| -> (bool, usize) {
        let mut rt = Runtime::with_text(
            EditorApp { edit: TextEdit::new(doc), override_fill: ov, highlights: Vec::new(), editor_w: 360.0 },
            editor_view,
            (400.0, 120.0),
            Env::new(true, 1.0),
            embedded_text(),
        );
        rt.frame(0.0);
        step_until_fill_idle(&mut rt, 1_500);
        let pl = editor_layout(&rt, "editor");
        let shaped = pl.paragraphs.iter().filter(|p| p.is_shaped()).count();
        (pl.waiting(), shaped)
    };

    // 1. Small (< 64 KiB) default drains completely.
    let (small_wait, small_shaped) = run_case(&small_doc, None);
    assert!(!small_wait && small_shaped == 500, "small default must drain completely");

    // 2. Small (< 64 KiB) with `.viewport_text_fill(true)` stays bounded.
    let (small_on_wait, small_on_shaped) = run_case(&small_doc, Some(true));
    assert!(small_on_wait && small_on_shaped < 200, "viewport_text_fill(true) must bound small input");

    // 3. Large (>= 64 KiB) default auto-enables viewport-bounded fill.
    let (large_wait, large_shaped) = run_case(&large_doc, None);
    assert!(large_wait && large_shaped < 300, "large default must auto-bound fill (shaped={large_shaped})");

    // 4. Large (>= 64 KiB) with `.viewport_text_fill(false)` drains completely.
    let (large_off_wait, large_off_shaped) = run_case(&large_doc, Some(false));
    assert!(!large_off_wait && large_off_shaped == 2_000, "viewport_text_fill(false) must drain completely");
}

#[test]
fn scroll_traversal_eviction_coalescing_zero_churn_and_width_vs_scale_parity() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let (doc, starts) = make_doc(4_096, "ok");
    let mut rt = Runtime::with_text(
        EditorApp { edit: TextEdit::new(&doc), override_fill: Some(true), highlights: Vec::new(), editor_w: 720.0 },
        editor_view,
        (760.0, 200.0),
        Env::new(true, 2.0),
        embedded_text(),
    );
    rt.frame(0.0);
    step_until_fill_idle(&mut rt, 128);

    // Traverse the entire document downward in large jumps, verifying bounded residency & coalescing.
    for row in (0..4_096).step_by(256) {
        scroll_to(&mut rt, "scroll", row as f64 * 18.0);
        step_until_fill_idle(&mut rt, 128);
    }
    let pl_end = editor_layout(&rt, "editor");
    let shaped_end = pl_end.paragraphs.iter().filter(|p| p.is_shaped()).count();
    assert!(pl_end.waiting(), "scrolled large editor must keep off-screen waiting runs");
    assert!(
        pl_end.paragraphs.iter().any(|p| !p.is_shaped() && p.is_run()),
        "evicted off-screen paragraphs must coalesce into is_run() records"
    );
    assert!(
        shaped_end < 600 && pl_end.paragraphs.len() < 700,
        "full traversal must evict far rows (shaped={shaped_end}, records={})",
        pl_end.paragraphs.len()
    );
    assert!(!rt.frame(1.0 / 60.0), "settled evicted editor must remain idle with zero spin");
    drop(pl_end);

    // Force full settle, then verify `evict_offscreen_text` re-attaches Lazy with ZERO churn.
    {
        let core = rt.core_mut();
        let idx = core.tree.nodes.iter().position(|n| n.named("editor")).unwrap();
        let Some(crate::text::TextLayout::Paragraphs(mut p)) = core.tree.nodes[idx].take_text_layout() else {
            panic!("missing layout");
        };
        let _ = core.text.fill_paragraphs_in_place(&mut p, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
        assert!(!p.waiting());
        core.tree.nodes[idx].set_text_layout(Some(crate::text::TextLayout::Paragraphs(p)));
    }
    let gen0 = rt.core().tree.text_fill_gen;
    let epoch0 = editor_node(&rt, "editor").epoch;
    let evicted = rt.core_mut().evict_offscreen_text(TRIM_EVICT_VIEWPORTS, Duration::MAX);
    assert!(evicted, "evict_offscreen_text must evict off-screen rows from fully settled layout");
    assert_eq!(rt.core().tree.text_fill_gen, gen0, "eviction must not bump text_fill_gen");
    assert_eq!(editor_node(&rt, "editor").epoch, epoch0, "eviction must not bump node epoch");
    assert!(!rt.core().commit.dirty, "eviction must not set commit.dirty");
    assert!(editor_layout(&rt, "editor").waiting(), "eviction must re-attach Lazy");
    while rt.core_mut().step_retired_text(true) {}

    // Jump to 3/4 down and edit one byte, matching the Entrpi acceptance sequence.
    let q3_byte = starts[3_072];
    scroll_to(&mut rt, "scroll", 3_072.0 * 18.0);
    rt.update(|s, _| {
        s.edit.set_caret(q3_byte);
        s.edit.insert("x");
    });
    rt.frame(1.0 / 60.0);
    step_until_fill_idle(&mut rt, 128);

    // 1. Width-narrow only (same scale 2.0): off-screen runs stay compact with bounded shaping.
    let shaped_before_narrow = rt.text.shaped;
    rt.update(|s, _| s.editor_w = 350.0);
    rt.set_viewport((389.0, 200.0), 2.0);
    rt.commit(&Tx::default());
    let _ = rt.core_mut().scene.frame();
    let narrow_delta = rt.text.shaped - shaped_before_narrow;
    assert!(editor_layout(&rt, "editor").waiting());
    assert!(narrow_delta < 400, "width-only narrow must not shape all 4,096 lines (got {narrow_delta})");
    rt.frame(1.0 / 60.0);
    step_until_fill_idle(&mut rt, 128);

    // 2. Display-scale only (2.0 -> 1.333): re-measures AsciiLine and keeps off-screen runs waiting.
    let shaped_before_scale = rt.text.shaped;
    rt.set_viewport((389.0, 200.0), 1.333);
    rt.frame(1.0 / 60.0);
    let scale_delta = rt.text.shaped - shaped_before_scale;
    let pl_scaled = editor_layout(&rt, "editor");
    assert!(pl_scaled.waiting(), "display-scale change must keep off-screen runs waiting");
    assert!(scale_delta < 400, "scale change must not eagerly shape all 4,096 lines (got {scale_delta})");
    let scaled_h = TextFlow::Paragraphs(&pl_scaled).height();
    drop(pl_scaled);

    // Compare height against a fresh cold runtime at scale 1.333.
    let edited_text = rt.state.edit.text.clone();
    let mut cold = Runtime::with_text(
        EditorApp { edit: TextEdit::new(edited_text), override_fill: Some(true), highlights: Vec::new(), editor_w: 350.0 },
        editor_view,
        (389.0, 200.0),
        Env::new(true, 1.333),
        embedded_text(),
    );
    cold.frame(0.0);
    let cold_h = TextFlow::Paragraphs(&editor_layout(&cold, "editor")).height();
    assert!((scaled_h - cold_h).abs() <= 1e-2, "scale-change height {scaled_h} vs cold {cold_h}");
}

#[test]
fn pinning_preserves_caret_extra_selections_highlights_and_ime_across_trim_and_rest() {
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let (doc, starts) = make_doc(2_000, "pinned invariant payload 0123456789");
    assert!(doc.len() >= AUTO_VIEWPORT_FILL_MIN_BYTES);

    let line_primary = starts[20];
    let line_extra = starts[100];
    let line_unpinned = starts[200];
    let line_highlight = starts[300];

    let mut edit = TextEdit::new(&doc);
    edit.set_selection(line_primary, line_primary + 8);
    assert!(edit.add_selection(line_extra, line_extra + 8));

    let hl = TextHighlight::new(line_highlight..line_highlight + 6, Color::WHITE.alpha(0.4));
    let mut rt = Runtime::with_text(
        EditorApp { edit, override_fill: None, highlights: vec![hl], editor_w: 360.0 },
        editor_view,
        (400.0, 120.0),
        Env::new(true, 1.0),
        embedded_text(),
    );
    rt.frame(0.0);

    // Ensure lines 20, 100, 200, and 300 are shaped by scrolling across them.
    for row in [20usize, 100, 200, 300] {
        scroll_to(&mut rt, "scroll", row as f64 * 18.0);
    }
    // Also prepare the primary/extra/highlight rows right before jumping far away.
    {
        let core = rt.core_mut();
        let idx = core.tree.nodes.iter().position(|n| n.named("editor")).unwrap();
        let Some(crate::text::TextLayout::Paragraphs(mut p)) = core.tree.nodes[idx].take_text_layout() else {
            panic!("missing layout");
        };
        for &b in &[line_primary, line_extra, line_unpinned, line_highlight] {
            core.text.prepare_byte(&mut p, b);
        }
        core.tree.nodes[idx].set_text_layout(Some(crate::text::TextLayout::Paragraphs(p)));
    }
    scroll_to(&mut rt, "scroll", 1_800.0 * 18.0);
    // Warm up a 3-viewport band around row 1,800 so `trim_unused()` (2 vp) vs `rest()` (1 vp) both tighten.
    {
        let core = rt.core_mut();
        let idx = core.tree.nodes.iter().position(|n| n.named("editor")).unwrap();
        let Some(crate::text::TextLayout::Paragraphs(mut p)) = core.tree.nodes[idx].take_text_layout() else {
            panic!("missing layout");
        };
        let _ = core.text.fill_paragraphs_in_place(&mut p, Duration::MAX, (1_800.0 * 18.0, 1_800.0 * 18.0 + 120.0), 3.0 * 120.0);
        core.tree.nodes[idx].set_text_layout(Some(crate::text::TextLayout::Paragraphs(p)));
    }
    let shaped_before_trim = shaped_count(&rt, "editor");
    rt.core_mut().trim_unused();
    let shaped_after_trim = shaped_count(&rt, "editor");
    assert!(shaped_after_trim < shaped_before_trim, "trim_unused must tighten to 2 viewports");

    let assert_pins = |rt: &Runtime<EditorApp>, phase: &str| {
        let pl = editor_layout(rt, "editor");
        let flow = TextFlow::Paragraphs(&pl);
        assert!(flow.piece_at(line_primary).shaped, "{phase}: primary selection must stay pinned");
        assert!(flow.piece_at(line_extra).shaped, "{phase}: extra selection must stay pinned");
        assert!(flow.piece_at(line_highlight).shaped, "{phase}: TextHighlight must stay pinned");
        assert!(!flow.piece_at(line_unpinned).shaped, "{phase}: unpinned line 200 must be evicted");
    };
    assert_pins(&rt, "after trim_unused");

    rt.core_mut().rest();
    let shaped_after_rest = shaped_count(&rt, "editor");
    assert!(shaped_after_rest <= shaped_after_trim, "rest must tighten to 1 viewport");
    assert_pins(&rt, "after rest");

    // Active IME preedit pinning across `trim_unused()` and `rest()`.
    let mut rt_ime = Runtime::with_text(
        EditorApp { edit: TextEdit::new(&doc), override_fill: None, highlights: Vec::new(), editor_w: 360.0 },
        editor_view,
        (400.0, 120.0),
        Env::new(true, 1.0),
        embedded_text(),
    );
    rt_ime.frame(0.0);
    rt_ime.update(|s, tx| {
        s.edit.set_caret(line_primary);
        tx.focus("editor", false);
    });
    rt_ime.frame(1.0 / 60.0);
    rt_ime.ime(Ime::Preedit("nihongo".into(), Some((7, 7)), Vec::new()));
    rt_ime.frame(1.0 / 60.0);
    assert!(rt_ime.state.edit.preedit().is_some());
    let pre_disp = rt_ime.state.edit.display_preedit_start();
    let unpinned_disp = rt_ime.state.edit.display_map_cow().model_to_display(line_unpinned);
    scroll_to(&mut rt_ime, "scroll", 200.0 * 18.0);
    scroll_to(&mut rt_ime, "scroll", 1_800.0 * 18.0);
    rt_ime.core_mut().trim_unused();
    {
        let pl = editor_layout(&rt_ime, "editor");
        let flow = TextFlow::Paragraphs(&pl);
        assert!(flow.piece_at(pre_disp).shaped, "IME preedit must stay pinned after trim_unused");
        assert!(!flow.piece_at(unpinned_disp).shaped, "unpinned line 200 must be evicted during IME");
    }
    rt_ime.core_mut().rest();
    {
        let pl = editor_layout(&rt_ime, "editor");
        let flow = TextFlow::Paragraphs(&pl);
        assert!(flow.piece_at(pre_disp).shaped, "IME preedit must stay pinned after rest");
        assert!(!flow.piece_at(unpinned_disp).shaped, "unpinned line 200 must stay evicted after rest");
    }
}

#[test]
fn stale_epoch_fill_none_marks_relayout_and_stops_text_fill_due() {
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let (doc, _) = make_doc(2_000, "stale epoch payload text padding 0123456789");
    let mut rt = Runtime::with_text(
        EditorApp { edit: TextEdit::new(&doc), override_fill: Some(true), highlights: Vec::new(), editor_w: 360.0 },
        editor_view,
        (400.0, 120.0),
        Env::new(true, 1.0),
        embedded_text(),
    );
    rt.frame(0.0);
    scroll_to(&mut rt, "scroll", 500.0 * 18.0);
    assert!(rt.core().text_fill_due(), "scrolled waiting editor must initially report text_fill_due");

    // Advance `shaped_epoch` via a non-system-fallback family switch so `fill_paragraphs_in_place`
    // rejects the stale layout and returns `None`.
    assert!(rt.core_mut().text.set_families("IBM Plex Mono", "Inter"));
    assert_ne!(rt.core().text.text_epoch(), editor_node(&rt, "editor").text_epoch());
    assert!(!rt.core().commit.relayout);

    let more = rt.core_mut().fill_text_within(Duration::MAX, None, TextFillScope::All);
    assert!(!more, "stale-epoch None must not keep fill_text_within returning true");
    assert!(rt.core().commit.relayout, "stale-epoch None must schedule commit.relayout");
    assert!(rt.core().stale(), "scheduled relayout must mark runtime stale for the next frame");
    assert!(!rt.core().text_fill_due(), "stale-epoch None must clear text_rows so text_fill_due stops spinning");
}
#[test]
fn non_ascii_offscreen_paragraphs_settle_to_idle_in_bounded_frames() {
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let doc: String = (0..1_000)
        .map(|i| format!("café résumé naïve 日本語 row {i:04} ineligible payload text padding"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(doc.len() >= AUTO_VIEWPORT_FILL_MIN_BYTES);

    let mut rt = Runtime::with_text(
        EditorApp { edit: TextEdit::new(&doc), override_fill: None, highlights: Vec::new(), editor_w: 360.0 },
        editor_view,
        (400.0, 120.0),
        Env::new(true, 1.0),
        embedded_text(),
    );
    rt.frame(0.0);
    scroll_to(&mut rt, "scroll", 900.0 * 18.0);

    // Even with zero-duration eviction budgets, the monotonic scan cursor must settle cleanly.
    let mut zero_steps = 0usize;
    while rt.core_mut().fill_text_within(Duration::ZERO, None, TextFillScope::All) {
        zero_steps += 1;
        assert!(zero_steps <= 64, "zero-budget eviction over 1,000 non-ASCII lines must not spin forever");
    }
    assert!(!rt.core().text_fill_due(), "text_fill_due must be false after cursor completes");
    assert!(!rt.frame(1.0 / 60.0), "rt.frame must return false (idle) once eviction cursor finishes");
}

#[test]
fn ime_preedit_with_extra_selection_pins_composition_shifted_secondary_row() {
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let (doc, starts) = make_doc(2_000, "secondary ime pin payload");
    assert!(doc.len() >= AUTO_VIEWPORT_FILL_MIN_BYTES);

    let line_primary = starts[20];
    let line_extra = starts[100];
    let line_unpinned = starts[200];

    let mut edit = TextEdit::new(&doc);
    edit.set_caret(line_primary);
    assert!(edit.add_selection(line_extra, line_extra + 4));

    let mut rt = Runtime::with_text(
        EditorApp { edit, override_fill: None, highlights: Vec::new(), editor_w: 360.0 },
        editor_view,
        (400.0, 120.0),
        Env::new(true, 1.0),
        embedded_text(),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("editor", false));
    rt.frame(1.0 / 60.0);

    // Insert a long IME preedit (240 UTF-8 bytes, ~6 lines) so unshifted `display_index` would
    // point several rows before the true secondary selection.
    let pre = "あいうえお".repeat(16);
    assert!(pre.len() >= 200);
    let pre_len = pre.len();
    rt.ime(Ime::Preedit(pre, Some((pre_len, pre_len)), Vec::new()));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.edit.preedit().is_some());
    assert!(rt.state.edit.has_extra_carets());

    let pre_disp = rt.state.edit.display_preedit_start();
    let extra_disp = rt.state.edit.display_map_cow().model_to_display(line_extra);
    let unpinned_disp = rt.state.edit.display_map_cow().model_to_display(line_unpinned);
    assert!(extra_disp >= line_extra + pre_len, "secondary selection must be shifted by active preedit");

    // Shape the composition-shifted extra selection and unpinned control row, then scroll far away.
    {
        let core = rt.core_mut();
        let idx = core.tree.nodes.iter().position(|n| n.named("editor")).unwrap();
        let Some(crate::text::TextLayout::Paragraphs(mut p)) = core.tree.nodes[idx].take_text_layout() else {
            panic!("missing layout");
        };
        for &b in &[pre_disp, extra_disp, unpinned_disp] {
            core.text.prepare_byte(&mut p, b);
        }
        core.tree.nodes[idx].set_text_layout(Some(crate::text::TextLayout::Paragraphs(p)));
    }
    scroll_to(&mut rt, "scroll", 1_800.0 * 18.0);

    for phase in ["trim_unused", "rest"] {
        if phase == "trim_unused" {
            rt.core_mut().trim_unused();
        } else {
            rt.core_mut().rest();
        }
        let pl = editor_layout(&rt, "editor");
        let flow = TextFlow::Paragraphs(&pl);
        assert!(flow.piece_at(pre_disp).shaped, "{phase}: active IME preedit row must stay pinned");
        assert!(flow.piece_at(extra_disp).shaped, "{phase}: preedit-shifted secondary selection must stay pinned");
        assert!(!flow.piece_at(unpinned_disp).shaped, "{phase}: unpinned line 200 must be evicted");
    }
}

struct PropEditorApp {
    edit: TextEdit,
    editor_w: f32,
    align: crate::Align,
}

fn prop_editor_view(s: &PropEditorApp, _: &mut Cx<PropEditorApp>) -> El {
    let field = text_input(&s.edit, TextStyle::new(14.0, 400.0).lh(20.0))
        .key("editor")
        .w(s.editor_w)
        .align(s.align)
        .wrap_anywhere()
        .viewport_text_fill(true)
        .caret_blink(false)
        .on_edit(|st: &mut PropEditorApp| &mut st.edit);
    col()
        .key("scroll")
        .w_full()
        .h_full()
        .scroll(ScrollSpec { stick_bottom: false })
        .child(field)
}

#[test]
fn mixed_proportional_note_repeat_narrow_eviction_a11y_and_rest_lifecycle() {
    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut doc = String::new();
    let mut starts = Vec::with_capacity(1_800);
    for i in 0..1_800 {
        if i > 0 {
            doc.push('\n');
        }
        starts.push(doc.len());
        if i < 200 || (800..1_000).contains(&i) || i >= 1_200 {
            doc.push_str(&format!("row {i:04} ok"));
        } else if i < 800 {
            if i % 4 == 0 {
                doc.push_str(&format!("AVAVAVAVToToToToWaWaWaWaAVAVAVAVToToToToWaWaWaWa{i:04}AVAVAVAV"));
            } else {
                doc.push_str(&format!(
                    "clean {i:04} AV To Wa amber lantern orchard quiet harbor copper meadow signal drift"
                ));
            }
        } else {
            doc.push_str(&format!(
                "dirty {i:04} a->b amber lantern orchard quiet harbor copper meadow signal drift"
            ));
        }
    }
    assert!(doc.len() >= AUTO_VIEWPORT_FILL_MIN_BYTES);

    let mut rt = Runtime::with_text(
        PropEditorApp { edit: TextEdit::new(&doc), editor_w: 720.0, align: crate::Align::Start },
        prop_editor_view,
        (760.0, 200.0),
        Env::new(true, 1.0),
        embedded_text(),
    );
    rt.frame(0.0);
    step_until_fill_idle(&mut rt, 256);

    // Shape rows covering both clean wide (200..800) and dirty wide (1000..1200) while leaving tail waiting.
    {
        let core = rt.core_mut();
        let idx = core.tree.nodes.iter().position(|n| n.named("editor")).unwrap();
        let Some(crate::text::TextLayout::Paragraphs(mut p)) = core.tree.nodes[idx].take_text_layout() else {
            panic!("missing layout");
        };
        let _ = core.text.fill_paragraphs_in_place(&mut p, Duration::MAX, (0.0, 24_200.0), 0.0);
        core.tree.nodes[idx].set_text_layout(Some(crate::text::TextLayout::Paragraphs(p)));
    }

    // Narrow 720 -> 350, then widen back 350 -> 720 and run bounded background eviction to idle.
    rt.update(|s, _| s.editor_w = 350.0);
    rt.set_viewport((389.0, 200.0), 1.0);
    rt.frame(1.0 / 60.0);
    step_until_fill_idle(&mut rt, 256);

    rt.update(|s, _| s.editor_w = 720.0);
    rt.set_viewport((760.0, 200.0), 1.0);
    rt.frame(1.0 / 60.0);
    step_until_fill_idle(&mut rt, 256);
    // `rt.update` sets `commit.dirty = true`, so `step.rs` keeps the resize on the default
    // 0.3 s SETTLE frame spring even after background eviction finishes; wait for it to settle.
    let mut settled = false;
    for _ in 0..180 {
        let animating = rt.frame(1.0 / 60.0);
        if !animating && !rt.core().text_fill_due() && !rt.core().text.has_retired_paragraphs() {
            settled = true;
            break;
        }
    }
    assert!(settled, "mixed proportional editor resize spring must settle within 180 frames");
    assert!(!rt.core().text_fill_due(), "bounded eviction with spared rows must settle text_fill_due");
    assert!(!rt.frame(1.0 / 60.0), "settled mixed proportional editor must not spin");

    {
        let pl = editor_layout(&rt, "editor");
        let flow = TextFlow::Paragraphs(&pl);
        assert!(pl.waiting(), "off-screen clean proportional rows must remain waiting");
        assert!(!flow.piece_at(starts[400]).shaped, "wide clean off-screen row must be evicted");
        assert!(flow.piece_at(starts[1_050]).shaped, "wide !can_shape off-screen row must be spared");
    }

    // Repeat narrow 720 -> 350: off-screen clean rows stay deferred and spared rows stay shaped (0 reshape).
    let shaped_before = rt.text.shaped;
    rt.update(|s, _| s.editor_w = 350.0);
    rt.set_viewport((389.0, 200.0), 1.0);
    rt.commit(&Tx::default());
    let _ = rt.core_mut().scene.frame();
    assert_eq!(rt.text.shaped, shaped_before, "repeat narrow must rebuild 0 off-screen layouts");

    // Accessibility line parity (including kerning across soft-wrap boundaries on `AVAVAV...`).
    {
        let pl = editor_layout(&rt, "editor");
        assert!(pl.waiting());
        let mut drained = Rc::clone(&pl);
        let mut drain_ts = embedded_text();
        let _ = drain_ts.fill_paragraphs_in_place(&mut drained, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
        assert!(!drained.waiting());
        let wait_lines = crate::a11y::text::runs::lines(TextFlow::Paragraphs(&pl), &doc, &[], 1.0, [0.0, 0.0]);
        let drain_lines = crate::a11y::text::runs::lines(TextFlow::Paragraphs(&drained), &doc, &[], 1.0, [0.0, 0.0]);
        assert_eq!(wait_lines.len(), drain_lines.len(), "a11y visual line count must match drained");
        let mut checked_soft_wrap = false;
        for (wl, dl) in wait_lines.iter().zip(&drain_lines) {
            assert_eq!(wl.range, dl.range, "a11y line byte range mismatch");
            assert_eq!(wl.lengths, dl.lengths, "a11y line lengths mismatch for {:?}", wl.range);
            assert_eq!(wl.rect.map(f32::to_bits), dl.rect.map(f32::to_bits), "a11y rect mismatch for {:?}", wl.range);
            let wp: Vec<u32> = wl.positions.iter().map(|v| v.to_bits()).collect();
            let dp: Vec<u32> = dl.positions.iter().map(|v| v.to_bits()).collect();
            let ww: Vec<u32> = wl.widths.iter().map(|v| v.to_bits()).collect();
            let dw: Vec<u32> = dl.widths.iter().map(|v| v.to_bits()).collect();
            assert_eq!(wp, dp, "a11y positions 0-ULP mismatch for {:?}", wl.range);
            assert_eq!(ww, dw, "a11y widths 0-ULP mismatch for {:?}", wl.range);
            let slice = &doc[wl.range.clone()];
            if slice.contains("AVAV") && !slice.ends_with('\n') && wl.range.end < doc.len() {
                checked_soft_wrap = true;
            }
        }
        assert!(checked_soft_wrap, "expected soft-wrapped AVAV line in a11y parity check");
    }

    // Widen back and trigger `trim_unused()` / `rest()` (`Duration::MAX`): spared rows evict cleanly.
    rt.update(|s, _| s.editor_w = 720.0);
    rt.set_viewport((760.0, 200.0), 1.0);
    rt.frame(1.0 / 60.0);
    step_until_fill_idle(&mut rt, 256);
    assert!(TextFlow::Paragraphs(&editor_layout(&rt, "editor")).piece_at(starts[1_050]).shaped);
    rt.core_mut().trim_unused();
    assert!(!TextFlow::Paragraphs(&editor_layout(&rt, "editor")).piece_at(starts[1_050]).shaped, "trim_unused must evict spared row");
    rt.core_mut().rest();
    assert!(!TextFlow::Paragraphs(&editor_layout(&rt, "editor")).piece_at(starts[1_050]).shaped, "rest must keep spared row evicted");
    assert!(!rt.core().text_fill_due(), "text_fill_due must stay false after rest");

    // Center and End alignments must extract all waiting a11y lines without truncation and match
    // aligned `rect[0]` / positions / widths of the drained layout bit-for-bit.
    let aligned_doc: String = (0..120)
        .map(|i| match i % 3 {
            0 => format!("AV To Wa centered row {i:03} amber lantern orchard quiet harbor copper meadow"),
            1 => format!("AVAVAVAVToToToToWaWaWaWaAVAVAVAVToToToToWaWaWaWa{i:03}AVAVAVAV"),
            _ => format!("short {i:03} ok"),
        })
        .collect::<Vec<_>>()
        .join("\n");
    for align in [crate::Align::Center, crate::Align::End] {
        let mut rt_al = Runtime::with_text(
            PropEditorApp { edit: TextEdit::new(&aligned_doc), editor_w: 350.0, align },
            prop_editor_view,
            (389.0, 200.0),
            Env::new(true, 1.0),
            embedded_text(),
        );
        rt_al.frame(0.0);
        let pl = editor_layout(&rt_al, "editor");
        assert!(pl.waiting(), "{align:?}: off-screen proportional lines must remain waiting");
        let mut drained = Rc::clone(&pl);
        let mut drain_ts = embedded_text();
        let _ = drain_ts.fill_paragraphs_in_place(&mut drained, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
        assert!(!drained.waiting());
        let wait_lines = crate::a11y::text::runs::lines(TextFlow::Paragraphs(&pl), &aligned_doc, &[], 1.0, [10.0, 4.0]);
        let drain_lines = crate::a11y::text::runs::lines(TextFlow::Paragraphs(&drained), &aligned_doc, &[], 1.0, [10.0, 4.0]);
        assert_eq!(wait_lines.len(), drain_lines.len(), "{align:?}: a11y lines must not truncate");
        assert_eq!(wait_lines.last().expect("last line").range.end, aligned_doc.len(), "{align:?}: must reach EOF");
        assert!(wait_lines.iter().any(|l| l.rect[0] > 20.0), "{align:?}: expected non-zero aligned x offset");
        for (wl, dl) in wait_lines.iter().zip(&drain_lines) {
            assert_eq!(wl.range, dl.range, "{align:?}: range mismatch");
            assert_eq!(wl.lengths, dl.lengths, "{align:?}: lengths mismatch");
            assert_eq!(wl.rect.map(f32::to_bits), dl.rect.map(f32::to_bits), "{align:?}: rect mismatch for {:?}", wl.range);
            let wp: Vec<u32> = wl.positions.iter().map(|v| v.to_bits()).collect();
            let dp: Vec<u32> = dl.positions.iter().map(|v| v.to_bits()).collect();
            let ww: Vec<u32> = wl.widths.iter().map(|v| v.to_bits()).collect();
            let dw: Vec<u32> = dl.widths.iter().map(|v| v.to_bits()).collect();
            assert_eq!(wp, dp, "{align:?}: positions mismatch for {:?}", wl.range);
            assert_eq!(ww, dw, "{align:?}: widths mismatch for {:?}", wl.range);
        }
    }
}

#[test]
fn waiting_row_field_lines_match_shaped_bounds_and_contextual_advances() {
    use crate::runtime::selection::field_lines::FocusedFieldLines;

    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));

    struct FillApp {
        edit: TextEdit,
        width: f32,
        fill: Option<bool>,
    }

    fn fill_view(s: &FillApp, _: &mut Cx<FillApp>) -> El {
        let mut field = text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .key("editor")
            .w(s.width)
            .wrap_anywhere()
            .caret_blink(false)
            .on_edit(|st: &mut FillApp| &mut st.edit);
        if let Some(enabled) = s.fill {
            field = field.viewport_text_fill(enabled);
        }
        col()
            .key("scroll")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .child(field)
    }

    let make_padded = |body: &str| -> String {
        let mut out = String::with_capacity(1_024 * 64);
        for i in 0..1_024usize {
            let row = format!("{i:06} {body}");
            out.push_str(&row);
            if row.len() < 63 {
                out.push_str(&" ".repeat(63 - row.len()));
            }
            out.push('\n');
        }
        out
    };

    let make_rt = |doc: &str, width: f32, fill: Option<bool>, scale: f32| {
        let mut edit = TextEdit::new(doc);
        edit.focused = true;
        let mut rt = Runtime::with_text(
            FillApp { edit, width, fill },
            fill_view,
            (width.max(200.0), 300.0),
            Env::new(true, scale),
            embedded_text(),
        );
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("editor", false));
        rt.frame(1.0 / 60.0);
        step_until_fill_idle(&mut rt, 512);
        rt
    };

    let assert_lines_eq = |a: &[crate::runtime::selection::field_lines::FieldLine],
                           b: &[crate::runtime::selection::field_lines::FieldLine],
                           label: &str| {
        assert_eq!(a.len(), b.len(), "{label}: line count mismatch");
        for (i, (la, lb)) in a.iter().zip(b).enumerate() {
            assert_eq!(la.range, lb.range, "{label}[{i}]: range");
            assert_eq!(la.lengths, lb.lengths, "{label}[{i}]: lengths");
            assert_eq!(la.rect.map(f32::to_bits), lb.rect.map(f32::to_bits), "{label}[{i}]: rect {:?} vs {:?}", la.rect, lb.rect);
            assert_eq!(
                la.positions.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                lb.positions.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                "{label}[{i}]: positions",
            );
            assert_eq!(
                la.widths.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                lb.widths.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                "{label}[{i}]: widths",
            );
            assert_eq!((la.rtl, la.continues_line), (lb.rtl, lb.continues_line), "{label}[{i}]: flags");
        }
    };

    let draft_doc = make_padded("draft today");
    let arrow_doc = make_padded("x=>x");
    let wrap_doc = make_padded("hello world x=>x arrow x->x is a test of wrap");
    assert!(draft_doc.len() >= 64 * 1024 && arrow_doc.len() >= 64 * 1024 && wrap_doc.len() >= 64 * 1024);

    // Pick a narrow width (starting at 140 pt = 156 pt viewport minus TextArea's 2 * 8 pt padding)
    // where bounded proportional wrapping proves break positions and stays deferred across scales.
    let wrap_w = [140.0_f32, 138.0, 160.0, 180.0, 200.0, 220.0, 250.0, 280.0]
        .into_iter()
        .find(|&w| {
            [1.333_f32, 1.25].iter().all(|&sc| {
                let probe = make_rt(&wrap_doc, w, None, sc);
                let pl = editor_layout(&probe, "editor");
                pl.waiting() && pl.paragraphs.iter().map(|p| p.lines as usize).sum::<usize>() > 2_000
            })
        })
        .expect("expected a narrow width where wrap_doc both wraps and stays deferred");

    for (name, doc, width, scales) in [
        ("draft", &draft_doc, 1_100.0_f32, &[1.333_f32, 1.25, 1.0][..]),
        ("arrow", &arrow_doc, 1_100.0_f32, &[1.333_f32, 1.25][..]),
        ("wrap", &wrap_doc, wrap_w, &[1.333_f32, 1.25][..]),
    ] {
        let mut rt_def = make_rt(doc, width, None, scales[0]);
        let mut rt_full = make_rt(doc, width, Some(false), scales[0]);
        for &scale in scales {
            rt_def.set_viewport((width.max(200.0), 300.0), scale);
            rt_full.set_viewport((width.max(200.0), 300.0), scale);
            rt_def.frame(1.0 / 60.0);
            rt_full.frame(1.0 / 60.0);
            step_until_fill_idle(&mut rt_def, 512);
            step_until_fill_idle(&mut rt_full, 512);
            assert!(editor_layout(&rt_def, "editor").waiting(), "{name}@{scale}: default fill must stay deferred");
            assert!(!editor_layout(&rt_full, "editor").waiting(), "{name}@{scale}: full fill must finish");
            let shaped_before = shaped_count(&rt_def, "editor");
            let def_lines = rt_def.core().focused_field_lines().expect("def lines");
            let full_lines = rt_full.core().focused_field_lines().expect("full lines");
            assert_eq!(shaped_count(&rt_def, "editor"), shaped_before, "{name}@{scale}: query must not drain waiting rows");
            assert!(editor_layout(&rt_def, "editor").waiting(), "{name}@{scale}: offscreen rows must stay deferred after query");
            if name == "wrap" {
                assert!(def_lines.len() > 2_000, "{name}@{scale}: expected wrapped lines, got {}", def_lines.len());
            }
            assert_lines_eq(&def_lines, &full_lines, &format!("{name}@{scale}"));
        }
        // `focused_field_lines_with_reuse` stays consistent on deferred layouts.
        let FocusedFieldLines::Fresh { reuse: Some((stamp, bytes)), .. } =
            rt_def.core().focused_field_lines_with_reuse(None)
        else {
            panic!("{name}: expected Fresh reuse token");
        };
        assert!(matches!(
            rt_def.core().focused_field_lines_with_reuse(Some((stamp, &bytes))),
            FocusedFieldLines::Reused(s) if s == stamp,
        ));
    }

    // Center and End aligned unwrapped `x=>x` rows match drained `rect[0]`, positions, and widths.
    let align_arrow: String = (0..120).map(|i| format!("{i:04} x=>x")).collect::<Vec<_>>().join("\n");
    for align in [crate::Align::Center, crate::Align::End] {
        let mut rt = Runtime::with_text(
            PropEditorApp { edit: TextEdit::new(&align_arrow), editor_w: 350.0, align },
            prop_editor_view,
            (389.0, 200.0),
            Env::new(true, 1.333),
            embedded_text(),
        );
        rt.frame(0.0);
        let pl = editor_layout(&rt, "editor");
        assert!(pl.waiting(), "{align:?}: arrow rows must defer");
        let mut drained = Rc::clone(&pl);
        let mut ts = embedded_text();
        let _ = ts.fill_paragraphs_in_place(&mut drained, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY);
        let wl = crate::a11y::text::runs::lines(TextFlow::Paragraphs(&pl), &align_arrow, &[], 1.333, [0.0, 0.0]);
        let dl = crate::a11y::text::runs::lines(TextFlow::Paragraphs(&drained), &align_arrow, &[], 1.333, [0.0, 0.0]);
        assert_eq!(wl.len(), dl.len());
        for (i, (a, b)) in wl.iter().zip(&dl).enumerate() {
            assert_eq!(a.rect.map(f32::to_bits), b.rect.map(f32::to_bits), "{align:?}[{i}] rect");
            assert_eq!(
                a.positions.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                b.positions.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                "{align:?}[{i}] positions",
            );
            assert_eq!(
                a.widths.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                b.widths.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                "{align:?}[{i}] widths",
            );
        }
    }
}
