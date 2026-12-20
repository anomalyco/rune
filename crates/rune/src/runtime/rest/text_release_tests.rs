//! Regression tests for idle-rest release and lazy on-demand rematerialization of off-screen
//! non-input `TextLayout`s (`W22-RELEASE-OFFSCREEN-TEXT-LAYOUT`).

use std::collections::HashSet;

use crate::text::{PositionedText, TextLayout};
use crate::{
    Color, Cx, El, Env, Key, KeyEvent, Mods, Runtime, ScrollSpec, TextEdit, TextHighlight,
    TextPath, TextStyle, col, el, memo, positioned_text, text, text_input,
};

fn body_style() -> TextStyle {
    TextStyle::new(13.0, 400.0).lh(18.0)
}

fn node_idx<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core()
        .tree
        .nodes
        .iter()
        .position(|n| n.named(key))
        .unwrap_or_else(|| panic!("missing node keyed {key:?}"))
}

fn long_code_block(seed: usize) -> String {
    (0..14)
        .map(|line| format!("let v_{seed}_{line} = compute_step({seed}, {line});"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn rest_releases_offscreen_text_layouts_and_rematerializes_byte_identically() {
    fn doc_view(_: &(), _: &mut Cx<()>) -> El {
        let mut items = Vec::with_capacity(161);
        for i in 0..160 {
            items.push(
                text(format!(
                    "Paragraph {i:03}: quiet amber lantern drift across the harbor meadow with enough words to wrap across multiple lines."
                ))
                .key(format!("p-{i}"))
                .font(body_style())
                .color(Color::WHITE)
                .wrap()
                .w_full(),
            );
            if i == 120 {
                items.push(
                    text(long_code_block(120))
                        .key("code-120")
                        .font(body_style())
                        .color(Color::WHITE)
                        .by_line()
                        .w_full(),
                );
            }
        }
        col()
            .key("scroll")
            .size(320.0, 200.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .children(items)
    }

    let env = Env::new(true, 1.0);
    let mut rested = Runtime::new((), doc_view, (320.0, 200.0), env);
    let mut control = Runtime::new((), doc_view, (320.0, 200.0), env);
    #[cfg(debug_assertions)]
    {
        rested.set_paint_keep_strict(true);
        control.set_paint_keep_strict(true);
    }
    rested.frame(0.0);
    control.frame(0.0);

    assert!(
        rested.core().commit.eager_scroll_cull.is_empty(),
        "auto-height scrolled paragraphs must not use EagerCullViewport",
    );
    assert!(rested.core().tree.nodes.len() >= 128);

    let p120 = node_idx(&rested, "p-120");
    let code120 = node_idx(&rested, "code-120");
    assert!(!rested.core().paint.was_seen(p120, false));
    assert!(!rested.core().paint.was_seen(code120, false));
    assert!(matches!(
        rested.core().tree.nodes[code120].text_layout(),
        Some(TextLayout::Paragraphs(_))
    ));

    let cached_before = rested.core().text.cached_layout_count();
    let p120_epoch = rested.core().tree.nodes[p120].epoch;
    let p120_text_epoch = rested.core().tree.nodes[p120].text_epoch();
    let code120_epoch = rested.core().tree.nodes[code120].epoch;
    let code120_text_epoch = rested.core().tree.nodes[code120].text_epoch();
    let p120_taffy = rested.core().tree.nodes[p120].taffy;
    let p120_box = rested.core().commit.layout.box_layout(p120_taffy);

    rested.rest();
    assert!(!rested.stale(), "idle rest must not dirty the runtime");
    assert!(
        rested.core().tree.has_released_text_layouts,
        "expected has_released_text_layouts after releasing offscreen nodes",
    );

    let mut visible_single_addrs = HashSet::new();
    let mut released_count = 0usize;
    for (i, n) in rested.core().tree.nodes.iter().enumerate() {
        if !n.has_text() {
            continue;
        }
        if rested.core().paint.was_seen(i, false) {
            assert!(
                n.text_layout().is_some() && !n.layout_released(),
                "seen node {i} ({:?}) must stay warm across rest()",
                n.key,
            );
            if let Some(TextLayout::Single(l)) = n.text_layout() {
                visible_single_addrs.insert(std::ptr::from_ref(&**l).addr());
            }
        } else {
            assert!(
                n.text_layout().is_none() && n.layout_released(),
                "unseen node {i} ({:?}) must release its TextLayout at rest()",
                n.key,
            );
            released_count += 1;
        }
    }
    assert!(!visible_single_addrs.is_empty());
    assert!(
        released_count > 100,
        "expected >100 released nodes, got {released_count}"
    );
    assert_eq!(
        rested.core().text.cached_layout_count(),
        visible_single_addrs.len(),
        "cached_layout_count must drop to distinct visible single layouts (before={cached_before})",
    );
    assert_eq!(rested.core().tree.nodes[p120].epoch, p120_epoch);
    assert_eq!(rested.core().tree.nodes[p120].text_epoch(), p120_text_epoch);
    assert_eq!(rested.core().tree.nodes[code120].epoch, code120_epoch);
    assert_eq!(
        rested.core().tree.nodes[code120].text_epoch(),
        code120_text_epoch
    );

    // Second rest() is idempotent.
    rested.rest();
    assert_eq!(
        rested.core().text.cached_layout_count(),
        visible_single_addrs.len()
    );

    // Scroll both runtimes directly to p-120 and code-120 and verify byte-identical instances.
    let target_y = (control.core().node_target(p120)[1] - 12.0).max(0.0);
    for rt in [&mut rested, &mut control] {
        rt.update(|_, tx| {
            tx.instant();
            tx.scroll_to_instant("scroll", 0.0, target_y);
        });
        rt.frame(1.0 / 60.0);
    }

    assert!(rested.core().tree.nodes[p120].text_layout().is_some());
    assert!(!rested.core().tree.nodes[p120].layout_released());
    assert!(rested.core().tree.nodes[code120].text_layout().is_some());
    assert!(!rested.core().tree.nodes[code120].layout_released());
    assert_eq!(rested.core().tree.nodes[p120].epoch, p120_epoch);
    assert_eq!(rested.core().tree.nodes[p120].text_epoch(), p120_text_epoch);
    assert_eq!(rested.core().tree.nodes[p120].taffy, p120_taffy);
    let after_box = rested.core().commit.layout.box_layout(p120_taffy);
    assert_eq!(
        [after_box.x, after_box.y, after_box.w, after_box.h].map(f32::to_bits),
        [p120_box.x, p120_box.y, p120_box.w, p120_box.h].map(f32::to_bits),
    );
    assert_eq!(rested.paint_keep_mismatches(), 0);
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&rested.instances),
        bytemuck::cast_slice::<_, u8>(&control.instances),
        "rematerialized offscreen text must render byte-identically to control",
    );
}

#[test]
fn rest_release_preserves_selection_copy_find_and_a11y_parity() {
    fn doc_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(320.0, 200.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .selection_group(true)
            .children((0..140).map(|i| {
                let mut t = text(format!(
                    "Selectable row {i:03}: copper signal drift across harbor ridge."
                ))
                .key(format!("p-{i}"))
                .font(body_style())
                .color(Color::WHITE)
                .wrap()
                .w_full()
                .selectable(true);
                if i == 120 {
                    t = t.text_highlight(TextHighlight::new(0..10, Color::WHITE).key("hl-target"));
                }
                t
            }))
    }

    let env = Env::new(true, 1.0);
    let mut rested = Runtime::new((), doc_view, (320.0, 200.0), env);
    let mut control = Runtime::new((), doc_view, (320.0, 200.0), env);
    rested.frame(0.0);
    control.frame(0.0);
    rested.rest();

    let p100 = node_idx(&rested, "p-100");
    let p105 = node_idx(&rested, "p-105");
    let p120 = node_idx(&rested, "p-120");
    assert!(rested.core().tree.nodes[p100].layout_released());
    assert!(rested.core().tree.nodes[p100].text_layout().is_none());
    // Highlighted offscreen nodes remain pinned so &self find_highlight stays exact.
    assert!(!rested.core().tree.nodes[p120].layout_released());
    assert!(rested.core().tree.nodes[p120].text_layout().is_some());

    let hl_rested = rested.core().find_highlight("hl-target");
    let hl_control = control.core().find_highlight("hl-target");
    assert!(hl_control.is_some());
    assert_eq!(hl_rested, hl_control, "find_highlight parity across rest()");

    // Selection + copy over released offscreen paragraphs.
    rested.core_mut().select_span(p100, p105);
    control.core_mut().select_span(p100, p105);
    assert!(rested.selected_text().is_some());
    assert_eq!(rested.selected_text(), control.selected_text());
    assert_eq!(rested.copy_text(), control.copy_text());

    // Activating accessibility rematerializes released layouts and matches control.
    rested.a11y_activate("test");
    control.a11y_activate("test");
    assert!(
        rested
            .core()
            .tree
            .nodes
            .iter()
            .all(|n| !n.layout_released()),
        "a11y_activate must rematerialize released text layouts",
    );
    let snap = |rt: &mut Runtime<()>| {
        let up = rt.a11y_update().expect("initial a11y update");
        let mut rows: Vec<_> = up
            .nodes
            .into_iter()
            .map(|(id, n)| {
                (
                    id,
                    n.role(),
                    n.value().map(str::to_owned),
                    n.label().map(str::to_owned),
                )
            })
            .collect();
        rows.sort_by_key(|(id, ..)| *id);
        rows
    };
    assert_eq!(snap(&mut rested), snap(&mut control));

    // Resting while a11y is active must not release layouts.
    rested.rest();
    assert!(
        rested
            .core()
            .tree
            .nodes
            .iter()
            .all(|n| !n.layout_released())
    );
}

#[test]
fn rest_release_skips_protected_node_kinds() {
    struct State {
        edit: TextEdit,
        positioned: PositionedText,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut items: Vec<El> = (0..140)
            .map(|i| {
                text(format!(
                    "Filler paragraph {i:03} for offscreen scroll padding."
                ))
                .key(format!("p-{i}"))
                .font(body_style())
                .color(Color::WHITE)
                .wrap()
                .w_full()
            })
            .collect();
        items.push(
            text_input(&s.edit, body_style())
                .key("off-input")
                .on_edit(|s: &mut State| &mut s.edit)
                .w_full(),
        );
        items.push(
            el().key("off-secure-wrap")
                .secure()
                .child(text("secret-value").key("off-secure").font(body_style())),
        );
        items.push(
            text("selected-offscreen")
                .key("off-selected")
                .font(body_style())
                .selectable(true),
        );
        items.push(
            text("focused-offscreen")
                .key("off-focused")
                .font(body_style())
                .focusable(true),
        );
        items.push(
            text("A very long string that will definitely be truncated inside a narrow box")
                .key("off-elided")
                .font(body_style())
                .w(40.0)
                .truncate(),
        );
        items.push(
            text("A very long string that wraps and gets clamped to a single line in a narrow box")
                .key("off-clamped")
                .font(body_style())
                .w(40.0)
                .wrap()
                .max_lines(1),
        );
        items.push(
            text("glide-wrap offscreen sentence")
                .key("off-glide")
                .font(body_style())
                .wrap()
                .w_full()
                .reflow_motion(crate::tok::motion::DEFAULT)
                .glide_wrap(),
        );
        items.push(positioned_text(&s.positioned).key("off-positioned"));
        items.push(
            text("curved")
                .key("off-path")
                .font(body_style())
                .text_path(TextPath::arc([40.0, 40.0], 20.0, -2.0, -1.0)),
        );
        col()
            .key("scroll")
            .size(320.0, 200.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .children(items)
    }

    let state = State {
        edit: TextEdit::new("editable input"),
        positioned: PositionedText::new(
            "hi",
            vec![[0.0, 0.0, 10.0, 14.0], [10.0, 0.0, 10.0, 14.0]],
        ),
    };
    let mut rt = Runtime::new(state, view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let sel_i = node_idx(&rt, "off-selected");
    let focus_i = node_idx(&rt, "off-focused");
    let focus_path = rt.core().tree.nodes[focus_i].path.to_string();
    rt.core_mut().select_span(sel_i, sel_i);
    rt.set_focus(Some(focus_path), false);
    assert_eq!(rt.core().focused_index(), Some(focus_i));
    assert!(!rt.core().paint.was_seen(sel_i, false));
    assert!(!rt.core().paint.was_seen(focus_i, false));
    assert!(
        rt.core().tree.nodes[node_idx(&rt, "off-input")]
            .input
            .is_some()
    );
    assert!(
        rt.core().tree.nodes[node_idx(&rt, "off-glide")]
            .glide_layout()
            .is_some()
    );
    assert!(
        rt.core().tree.nodes[node_idx(&rt, "off-elided")]
            .elided
            .is_some()
    );
    assert!(
        rt.core().tree.nodes[node_idx(&rt, "off-clamped")]
            .elided
            .is_some()
    );

    rt.rest();

    let filler = node_idx(&rt, "p-80");
    assert!(
        rt.core().tree.nodes[filler].text_layout().is_none()
            && rt.core().tree.nodes[filler].layout_released(),
        "plain offscreen filler p-80 must be released",
    );

    for key in [
        "off-input",
        "off-secure",
        "off-selected",
        "off-focused",
        "off-elided",
        "off-clamped",
        "off-glide",
        "off-path",
    ] {
        let i = node_idx(&rt, key);
        let n = &rt.core().tree.nodes[i];
        assert!(
            n.text_layout().is_some() && !n.layout_released(),
            "protected offscreen node {key:?} must not be released",
        );
    }
    let pos_i = node_idx(&rt, "off-positioned");
    assert!(!rt.core().tree.nodes[pos_i].layout_released());
}

#[test]
fn rest_release_preserved_across_update_and_reused_without_losing_text() {
    fn view(tick: &u32, _: &mut Cx<u32>) -> El {
        let body = memo("body", 1u32, || {
            col().key("body").w_full().children((0..140).map(|i| {
                text(format!(
                    "Memo paragraph {i:03}: stable offscreen content preserved across updates."
                ))
                .key(format!("p-{i}"))
                .font(body_style())
                .color(Color::WHITE)
                .wrap()
                .w_full()
            }))
        });
        col()
            .key("root")
            .size(320.0, 224.0)
            .child(
                el().key("hdr").h(24.0).w_full().child(
                    text(format!("tick {tick}"))
                        .key("hdr-text")
                        .font(body_style()),
                ),
            )
            .child(
                col()
                    .key("scroll")
                    .h(200.0)
                    .w_full()
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(body),
            )
    }

    let env = Env::new(true, 1.0);
    let mut rt = Runtime::new(0u32, view, (320.0, 224.0), env);
    let mut control = Runtime::new(0u32, view, (320.0, 224.0), env);
    rt.frame(0.0);
    control.frame(0.0);
    rt.rest();

    let p120 = node_idx(&rt, "p-120");
    assert!(rt.core().tree.nodes[p120].layout_released());
    assert!(rt.core().tree.nodes[p120].text_layout().is_none());

    for r in [&mut rt, &mut control] {
        r.update(|tick, tx| {
            tx.instant();
            *tick += 1;
        });
        r.frame(1.0 / 60.0);
    }

    let p120_after = node_idx(&rt, "p-120");
    let n = &rt.core().tree.nodes[p120_after];
    assert!(n.layout_released() && n.text_layout().is_none());
    assert!(
        n.text_spec()
            .unwrap()
            .content_str()
            .contains("Memo paragraph 120")
    );

    let target_y = (control.core().node_target(node_idx(&control, "p-120"))[1] - 32.0).max(0.0);
    for r in [&mut rt, &mut control] {
        r.update(|_, tx| {
            tx.instant();
            tx.scroll_to_instant("scroll", 0.0, target_y);
        });
        r.frame(1.0 / 60.0);
    }
    let n_now = &rt.core().tree.nodes[node_idx(&rt, "p-120")];
    assert!(n_now.text_layout().is_some() && !n_now.layout_released());
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&rt.instances),
        bytemuck::cast_slice::<_, u8>(&control.instances),
    );
}

#[test]
fn rest_release_bank_stamp_incremental_capture_stays_in_sync() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);

    fn view(lit: &bool, _: &mut Cx<bool>) -> El {
        let body = memo("body", 1u32, || {
            col().key("body").w_full().children((0..140).map(|i| {
                text(format!(
                    "Bank stamp row {i:03}: offscreen text layout tracked across incremental builds."
                ))
                .key(format!("p-{i}"))
                .font(body_style())
                .color(Color::WHITE)
                .wrap()
                .w_full()
            }))
        });
        col()
            .key("root")
            .size(320.0, 212.0)
            .child(el().key("dot").size(8.0, 8.0).fill(if *lit {
                Color::WHITE
            } else {
                Color::BLACK
            }))
            .child(
                col()
                    .key("scroll")
                    .h(200.0)
                    .w_full()
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(body),
            )
    }

    let mut rt = Runtime::new(false, view, (320.0, 212.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let gen0 = rt.core().tree.text_release_gen;

    rt.rest();
    let gen1 = rt.core().tree.text_release_gen;
    assert!(
        gen1 > gen0,
        "releasing layouts must advance text_release_gen"
    );

    // Repeated rest is a no-op and must not bump text_release_gen.
    rt.rest();
    assert_eq!(rt.core().tree.text_release_gen, gen1);

    // Full build with released offscreen node populates prev_bank_stamps + prev_stamp_guard.
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let p120 = node_idx(&rt, "p-120");
    assert!(rt.core().tree.nodes[p120].layout_released());

    // Rematerialize offscreen node without bumping its epoch; incremental BankStamp capture must
    // see the bumped text_release_gen and fall back to capture_all without diverging.
    rt.core_mut().ensure_text_layout(p120);
    let gen2 = rt.core().tree.text_release_gen;
    assert!(
        gen2 > gen1,
        "ensure_text_layout must advance text_release_gen"
    );
    rt.core_mut().ensure_text_layout(p120);
    assert_eq!(rt.core().tree.text_release_gen, gen2);

    rt.update(|lit, tx| {
        tx.instant();
        *lit = true;
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.core().tree.nodes[node_idx(&rt, "p-120")]
            .text_layout()
            .is_some()
    );
}

#[test]
fn rest_release_caret_browse_doc_end_scrolls_to_released_node() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(320.0, 200.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .selection_group(true)
            .caret_browsing(true)
            .children((0..140).map(|i| {
                text(format!(
                    "Caret row {i:03}: document body line for caret-browse DocEnd navigation."
                ))
                .key(format!("p-{i}"))
                .font(body_style())
                .color(Color::WHITE)
                .wrap()
                .w_full()
                .selectable(true)
            }))
    }

    let mut rt = Runtime::new((), view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.key(KeyEvent {
        key: Key::Tab,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    let scroll_i = node_idx(&rt, "scroll");
    assert_eq!(rt.core().kbd.focused_index(&rt.core().tree), Some(scroll_i));
    let scroll_id = rt.core().tree.nodes[scroll_i].id;
    assert_eq!(
        rt.core()
            .scroll
            .scrolls
            .get(&scroll_id)
            .map_or(0.0, |s| s.offset),
        0.0
    );

    rt.rest();
    let last = node_idx(&rt, "p-139");
    assert!(rt.core().tree.nodes[last].layout_released());
    assert!(rt.core().tree.nodes[last].text_layout().is_none());

    let doc_end = if cfg!(target_os = "macos") {
        KeyEvent {
            key: Key::Down,
            mods: Mods {
                cmd: true,
                ..Mods::default()
            },
        }
    } else {
        KeyEvent {
            key: Key::End,
            mods: Mods {
                ctrl: true,
                ..Mods::default()
            },
        }
    };
    rt.key(doc_end);
    rt.frame(1.0 / 60.0);

    assert!(rt.core().tree.nodes[last].text_layout().is_some());
    assert!(!rt.core().tree.nodes[last].layout_released());
    let offset = rt
        .core()
        .scroll
        .scrolls
        .get(&scroll_id)
        .map_or(0.0, |s| s.offset);
    assert!(
        offset > 0.0,
        "DocEnd must scroll toward the released target node (offset={offset})"
    );
}

#[test]
fn rest_release_apply_select_request_populates_selection_boxes() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(320.0, 200.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .selection_group(true)
            .children((0..140).map(|i| {
                text(format!(
                    "Select request row {i:03}: programmatic selection rematerializes layout."
                ))
                .key(format!("p-{i}"))
                .font(body_style())
                .color(Color::WHITE)
                .wrap()
                .w_full()
                .selectable(true)
            }))
    }

    let mut rt = Runtime::new((), view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.rest();
    let p120 = node_idx(&rt, "p-120");
    assert!(rt.core().tree.nodes[p120].layout_released());
    assert!(rt.core().tree.nodes[p120].text_layout().is_none());

    rt.update(|_, tx| tx.select_text("p-120", 0..14));
    rt.frame(1.0 / 60.0);

    assert!(
        rt.core().tree.nodes[node_idx(&rt, "p-120")]
            .text_layout()
            .is_some()
    );
    assert_eq!(rt.selected_text().as_deref(), Some("Select request"));
    assert!(
        !rt.core().selection_boxes().is_empty(),
        "Tx::select_text on a released range must populate selection_boxes()",
    );
}

#[test]
fn rest_release_keeps_cached_layer_descendants_warm() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut items: Vec<El> = (0..140)
            .map(|i| {
                text(format!("Cache filler row {i:03} for offscreen padding."))
                    .key(format!("p-{i}"))
                    .font(body_style())
                    .color(Color::WHITE)
                    .wrap()
                    .w_full()
            })
            .collect();
        items.push(
            el().key("cached-box").cache().child(
                text("inside cache layer")
                    .key("cached-text")
                    .font(body_style())
                    .color(Color::WHITE),
            ),
        );
        col()
            .key("scroll")
            .size(320.0, 200.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .children(items)
    }

    let mut rt = Runtime::new((), view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let cached_i = node_idx(&rt, "cached-text");
    assert!(rt.core().tree.has_cache);
    assert!(!rt.core().paint.was_seen(cached_i, false));
    assert_eq!(
        rt.core().paint.cache_inside_scratch.get(cached_i).copied(),
        Some(true)
    );

    rt.rest();
    let filler = node_idx(&rt, "p-80");
    assert!(rt.core().tree.nodes[filler].text_layout().is_none());
    assert!(rt.core().tree.nodes[filler].layout_released());
    assert!(rt.core().tree.nodes[cached_i].text_layout().is_some());
    assert!(!rt.core().tree.nodes[cached_i].layout_released());
}
