use std::rc::Rc;

use super::*;
use crate::present::{PopulatedRange, RetainedLayerId, RetainedLayerSpec, ScrollConfig};
use crate::render::KIND_GLYPH;
use crate::{
    Color, Cx, El, Env, Ime, PaintCommand, Runtime, ScrollSpec, TextEdit, TextStyle, col, el,
    text_input,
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
        .filter(|i| i.params[1] == KIND_GLYPH)
        .map(|i| {
            (
                i.rect.map(f32::to_bits),
                i.uv.map(f32::to_bits),
                i.clip.map(f32::to_bits),
            )
        })
        .collect()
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
    let body = make_lines(2_048);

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
        rt.frame(0.0);
        let top_glyphs = glyph_quads(&rt.instances);
        assert!(
            !top_glyphs.is_empty(),
            "scale={scale}: frame 0 must emit visible top glyphs"
        );
        assert!(
            editor_layout(&rt, "editor").waiting(),
            "scale={scale}: 2,048-line editor must keep distant lines waiting on frame 0"
        );

        let sid = scroll_id(&rt, "scroll");

        // 1. Forward jump deep into the waiting interior: first jump frame must emit complete
        //    visible glyphs matching the settled viewport byte-for-byte while distant lines stay waiting.
        rt.core_mut().scroll.scrolls.get_mut(&sid).unwrap().offset = 28_000.0;
        rt.frame(1.0 / 60.0);
        let fwd_first = glyph_quads(&rt.instances);
        assert!(
            !fwd_first.is_empty(),
            "scale={scale}: forward jump frame 1 must not paint empty"
        );
        assert!(
            editor_layout(&rt, "editor").waiting(),
            "scale={scale}: forward jump must preserve waiting offscreen lines"
        );
        rt.core_mut().fill_text_near();
        rt.core_mut().paint.keep.off_once = true;
        rt.build();
        let fwd_settled = glyph_quads(&rt.instances);
        assert_eq!(
            fwd_first, fwd_settled,
            "scale={scale}: forward jump first-frame glyphs must match settled viewport byte-for-byte"
        );

        // 2. Reverse jump into another waiting region: identical first-frame completeness.
        rt.core_mut().scroll.scrolls.get_mut(&sid).unwrap().offset = 14_000.0;
        rt.frame(1.0 / 60.0);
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
        rt.core_mut().paint.keep.off_once = true;
        rt.build();
        let rev_settled = glyph_quads(&rt.instances);
        assert_eq!(
            rev_first, rev_settled,
            "scale={scale}: reverse jump first-frame glyphs must match settled viewport byte-for-byte"
        );

        // 3. Semantic snapshot after a jump into an unshaped region must emit non-empty text runs.
        rt.core_mut().scroll.scrolls.get_mut(&sid).unwrap().offset = 21_000.0;
        let snap = rt.frame_snapshot(1.0 / 60.0);
        let has_editor_text = snap.snapshot.commands.iter().any(|cmd| {
            matches!(cmd, PaintCommand::Text(run) if run.key.as_deref() == Some("editor") && !run.display.is_empty())
        });
        assert!(
            has_editor_text,
            "scale={scale}: frame_snapshot after jump must emit non-empty PaintCommand::Text"
        );

        // 4. Return to top (0.0): already shaped on frame 0, so repainting performs zero extra shaping.
        rt.core_mut().scroll.scrolls.get_mut(&sid).unwrap().offset = 0.0;
        let shaped_before = shaped_count(&rt, "editor");
        let gen_before = rt.core().tree.text_fill_gen;
        rt.core_mut().paint.keep.off_once = true;
        rt.build();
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
    let body = make_lines(2_048);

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
    rt_collapsed.frame(0.0);
    assert!(
        editor_layout(&rt_collapsed, "editor").waiting(),
        "scale(0.0) editor must keep waiting paragraphs unshaped"
    );
    let sid = scroll_id(&rt_collapsed, "scroll");
    rt_collapsed
        .core_mut()
        .scroll
        .scrolls
        .get_mut(&sid)
        .unwrap()
        .offset = 28_000.0;
    let shaped_before = shaped_count(&rt_collapsed, "editor");
    let gen_before = rt_collapsed.core().tree.text_fill_gen;
    rt_collapsed.core_mut().paint.keep.off_once = true;
    rt_collapsed.build();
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
    rt_rotated.frame(0.0);
    assert!(
        editor_layout(&rt_rotated, "editor").waiting(),
        "unclipped rotate(0.1) editor must keep waiting paragraphs unshaped"
    );
    let shaped_rot = shaped_count(&rt_rotated, "editor");
    let gen_rot = rt_rotated.core().tree.text_fill_gen;
    rt_rotated.core_mut().paint.keep.off_once = true;
    rt_rotated.build();
    assert_eq!(
        shaped_count(&rt_rotated, "editor"),
        shaped_rot,
        "unclipped rotate(0.1) repaint must not synchronously shape unbounded paragraphs"
    );
    assert_eq!(rt_rotated.core().tree.text_fill_gen, gen_rot);
    assert!(editor_layout(&rt_rotated, "editor").waiting());
}

#[test]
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
    rt.frame(0.0);
    assert!(
        editor_layout(&rt, "editor").waiting(),
        "800-line retained editor must leave offscreen paragraphs waiting on frame 0"
    );

    // Jump into the middle of the retained layer: on-screen rows must shape and emit glyphs on
    // jump frame 1 while offscreen overscan stays waiting and coverage stays partial/bounded.
    let sid = scroll_id(&rt, "scroller");
    rt.core_mut().scroll.scrolls.get_mut(&sid).unwrap().offset = 7_200.0;
    rt.frame(1.0 / 60.0);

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
        shaped < 500,
        "retained layer jump must keep synchronous fill bounded to viewport (shaped={shaped})"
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
    rt.frame(0.0);
    assert!(editor_layout(&rt, "editor").waiting());

    let sid = scroll_id(&rt, "scroll");

    // 1. Sole-owner in-place `Rc::as_ptr` reuse on scroll jump.
    rt.core_mut().scroll.scrolls.get_mut(&sid).unwrap().offset = 8_000.0;
    let (ptr0, id0) = editor_ptr_id(&rt, "editor");
    let shaped0 = shaped_count(&rt, "editor");
    rt.core_mut().paint.keep.off_once = true;
    rt.build();
    let (ptr1, id1) = editor_ptr_id(&rt, "editor");
    assert_eq!(
        ptr1, ptr0,
        "sole-owner prepaint fill must mutate ParagraphLayout in place"
    );
    assert!(id1 > id0, "in-place prepaint fill must advance ParagraphLayoutId");
    assert!(shaped_count(&rt, "editor") > shaped0);
    assert!(!glyph_quads(&rt.instances).is_empty());

    // 2. Held external `Rc<ParagraphLayout>` triggers CoW and keeps the snapshot immutable.
    rt.core_mut().scroll.scrolls.get_mut(&sid).unwrap().offset = 5_400.0;
    let held = editor_layout(&rt, "editor");
    let held_ptr = Rc::as_ptr(&held);
    let held_id = held.id();
    let held_shaped = held.paragraphs.iter().filter(|q| q.is_shaped()).count();
    rt.core_mut().paint.keep.off_once = true;
    rt.build();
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
