//! Regression tests for keeping a text field's selection visible while an in-window field menu
//! holds focus (#7714): live instances, `frame_snapshot` parity, `SelectionStyle` active/inactive
//! pair, caret suppression, overflowing `single_line_scroll` + `Cx::field_selection_rects`,
//! modal isolation (dialog/listbox/front-dialog/pane-scoped), non-modal fallback, and `.cache()`.

use std::cell::RefCell;

#[cfg(feature = "cpu-boot")]
use crate::render::cpu_boot::{CpuPainter, Scene as CpuScene, Target};
use crate::runtime::paint::blend::premul;
use crate::{
    App, AppSpec, Color, Cx, El, Env, FieldMenuRequest, Key, KeyEvent, PaintCommand, PopupEntry,
    Runtime, SelectionStyle, SnapshotFrame, TextEdit, TextStyle, Tx, col, el, row, text_input,
};

const ACTIVE_BG: Color = Color { r: 0.12, g: 0.42, b: 0.88, a: 1.0 };
const ACTIVE_INK: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
const INACTIVE_BG: Color = Color { r: 0.55, g: 0.55, b: 0.55, a: 1.0 };
const INACTIVE_INK: Color = Color { r: 0.15, g: 0.15, b: 0.15, a: 1.0 };
const PLAIN_SEL: Color = Color { r: 0.25, g: 0.55, b: 0.90, a: 0.8 };
#[cfg(feature = "cpu-boot")]
const CARD_BG: Color = Color { r: 0.12, g: 0.14, b: 0.18, a: 1.0 };

fn approx(a: f32, b: f32, eps: f32) -> bool { (a - b).abs() <= eps }
fn approx_color(a: Color, b: Color) -> bool {
    approx(a.r, b.r, 1e-3) && approx(a.g, b.g, 1e-3) && approx(a.b, b.b, 1e-3) && approx(a.a, b.a, 1e-3)
}
fn approx_rgba(a: [f32; 4], b: [f32; 4]) -> bool { (0..4).all(|k| approx(a[k], b[k], 1e-3)) }
fn approx_rect(a: [f32; 4], b: [f32; 4], eps: f32) -> bool { (0..4).all(|k| approx(a[k], b[k], eps)) }

fn snap_selections(frame: &SnapshotFrame, key: &str) -> Vec<([f32; 4], Color)> {
    frame.snapshot.commands.iter().filter_map(|cmd| match cmd {
        PaintCommand::Fill { key: Some(k), role: "selection", shape, color, .. } if k.as_ref() == key => Some((shape.rect, *color)),
        _ => None,
    }).collect()
}

fn snap_carets(frame: &SnapshotFrame) -> usize {
    frame.snapshot.commands.iter().filter(|c| matches!(c, PaintCommand::Caret { .. })).count()
}

fn snap_text_runs(frame: &SnapshotFrame, key: &str) -> Vec<(String, Color)> {
    frame.snapshot.commands.iter().filter_map(|cmd| match cmd {
        PaintCommand::Text(run) if run.key.as_deref() == Some(key) => {
            Some((run.display[run.bytes.clone()].to_owned(), run.color))
        }
        _ => None,
    }).collect()
}

fn live_selections<S: 'static>(rt: &Runtime<S>) -> Vec<([f32; 4], [f32; 4])> {
    rt.core().paint.selection_rect_indices.iter().map(|&idx| {
        let inst = &rt.core().instances[idx];
        (inst.rect, inst.fill)
    }).collect()
}

fn click<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing element {key:?}"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

fn focus_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    rt.update(|_, tx| tx.focus(key, false));
    rt.frame(0.0);
}

fn elem<S: 'static>(rt: &Runtime<S>, key: &str) -> crate::ElementInfo {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
}

#[cfg(feature = "cpu-boot")]
fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let scene = CpuScene::new(&rt.core().instances, &rt.core().text.atlas, &rt.core().images, (w, h), [0.0, 0.0, 0.0, 1.0])
        .srgb_blend(rt.core().paint.srgb_blend).spatial_nodes(rt.core().spatial_nodes());
    CpuPainter::new(1).paint(&scene, &mut Target::new(&mut px, w, h)).expect("cpu_boot paints");
    px
}

#[cfg(feature = "cpu-boot")]
fn assert_pixels_eq(got: &[u8], want: &[u8], w: u32, label: &str) {
    assert_eq!(got.len(), want.len(), "{label}: buffer length mismatch");
    for (i, (g, r)) in got.chunks_exact(4).zip(want.chunks_exact(4)).enumerate() {
        let d = g.iter().zip(r).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        assert!(d <= 1, "{label}: px ({},{}) diff={d} got={g:?} want={r:?}", i as u32 % w, i as u32 / w);
    }
}

#[test]
fn modal_and_non_modal_field_menu_keep_selection_with_inactive_style_and_zero_carets() {
    struct State { edit: TextEdit, menu: Option<FieldMenuRequest>, modal: bool, use_style: bool }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut field = text_input(&s.edit, TextStyle::new(14.0, 400.0))
            .key("field").label("Draft").on_edit(|s: &mut State| &mut s.edit).size(220.0, 32.0);
        field = if s.use_style {
            field.selection_style(SelectionStyle::new(ACTIVE_BG).ink(ACTIVE_INK).inactive(INACTIVE_BG, Some(INACTIVE_INK)))
        } else {
            field.selection_color(PLAIN_SEL)
        };
        let mut root = col().size(400.0, 300.0).child(field)
            .child(el().key("other").role("button").absolute(260.0, 4.0).size(80.0, 28.0).focusable(true));
        if let Some(req) = &s.menu {
            let mut surface = col().key("field-menu").role("menu").focus_group().absolute(req.point().x, req.point().y);
            if s.modal {
                surface = surface.modal_tx(true, |s: &mut State, tx: &mut Tx| { s.menu = None; tx.resolve_field_menu(None); });
            }
            for entry in req.menu().entries() {
                if let PopupEntry::Item(item) = entry {
                    let (id, enabled) = (item.id().to_owned(), item.is_enabled());
                    let mut item_el = el().key(format!("fm-{id}")).role("menuitem").size(120.0, 24.0).focusable(enabled).disabled(!enabled);
                    if enabled {
                        item_el = item_el.on_press(move |s: &mut State, tx: &mut Tx| { s.menu = None; tx.resolve_field_menu(Some(&id)); });
                    }
                    surface = surface.child(item_el);
                }
            }
            root = root.child(surface);
        }
        root
    }

    let board = crate::clipboard::memory();
    let spec = AppSpec::new("field-menu-sel", (400.0, 300.0), || State {
        edit: TextEdit::new("hello world"), menu: None, modal: true, use_style: true,
    }, view);
    let mut rt = App::new(spec)
        .on_field_menu(|s: &mut State, req: FieldMenuRequest, _| s.menu = Some(req))
        .headless_runtime((400.0, 300.0), Env::new(true, 1.0));
    rt.core_mut().host.force_field_menu_fallback = true;
    rt.use_clipboard(&board);
    rt.window_focus(true);
    rt.frame(0.0);

    focus_key(&mut rt, "field");
    rt.update(|s, _| { s.edit.set_selection(0, 5); s.edit.add_caret(11); });
    rt.frame(0.0);
    let srgb = rt.core().paint.srgb_blend;
    let live_active = live_selections(&rt);
    let snap_active = rt.frame_snapshot(0.0);
    let snap_sel_active = snap_selections(&snap_active, "field");
    assert_eq!((live_active.len(), snap_sel_active.len(), snap_carets(&snap_active)), (1, 1, 1));
    assert!(approx_rgba(live_active[0].1, premul(ACTIVE_BG, 1.0, srgb)));
    assert!(approx_color(snap_sel_active[0].1, ACTIVE_BG));
    assert!(approx_rect(live_active[0].0, snap_sel_active[0].0, 0.5));

    // Open modal field menu: field blurs, keeps inactive selection, emits zero carets.
    rt.key(KeyEvent::from(Key::ContextMenu));
    rt.frame(0.0);
    assert!(rt.state.menu.is_some() && !rt.state.edit.focused);
    let info = elem(&rt, "field");
    assert!(!info.focused && info.caret.is_none() && info.preedit_range.is_none() && info.edit_range == Some([0, 5]));
    let live_open = live_selections(&rt);
    let snap_open = rt.frame_snapshot(0.0);
    let snap_sel_open = snap_selections(&snap_open, "field");
    assert_eq!((live_open.len(), snap_sel_open.len(), snap_carets(&snap_open)), (1, 1, 0));
    assert!(approx_rgba(live_open[0].1, premul(INACTIVE_BG, 1.0, srgb)));
    assert!(approx_color(snap_sel_open[0].1, INACTIVE_BG));
    assert!(approx_rect(live_open[0].0, live_active[0].0, 0.5) && approx_rect(snap_sel_open[0].0, live_open[0].0, 0.5));

    // Escape closes menu and restores active selection.
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.0);
    assert!(rt.state.menu.is_none() && rt.state.edit.focused);
    assert!(approx_color(snap_selections(&rt.frame_snapshot(0.0), "field")[0].1, ACTIVE_BG));

    // Without SelectionStyle, unfocused menu-held selection uses inp.selection.
    rt.update(|s, _| s.use_style = false);
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::ContextMenu));
    rt.frame(0.0);
    let snap_plain = rt.frame_snapshot(0.0);
    assert!(approx_color(snap_selections(&snap_plain, "field")[0].1, PLAIN_SEL) && snap_carets(&snap_plain) == 0);

    // Copy keeps selection and writes clipboard.
    click(&mut rt, "fm-copy");
    assert_eq!(board.content().as_ref().map(|c| c.text()), Some("hello"));
    assert!(rt.state.edit.focused && rt.state.edit.range() == (0, 5));

    // Non-modal fallback menu keeps selection while menuitem is focused and hides on outside focus.
    rt.update(|s, _| s.modal = false);
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::ContextMenu));
    rt.frame(0.0);
    focus_key(&mut rt, "fm-copy");
    assert!(!rt.state.edit.focused && snap_selections(&rt.frame_snapshot(0.0), "field").len() == 1);
    click(&mut rt, "other");
    assert!(snap_selections(&rt.frame_snapshot(0.0), "field").is_empty());

    // Re-focus and Cut via modal menu removes selected text and clears selection.
    rt.update(|s, tx| { s.modal = true; s.menu = None; tx.resolve_field_menu(None); });
    rt.frame(0.0);
    focus_key(&mut rt, "field");
    rt.update(|s, _| s.edit.set_selection(0, 5));
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::ContextMenu));
    rt.frame(0.0);
    click(&mut rt, "fm-cut");
    assert_eq!(rt.state.edit.text, " world");
    assert_eq!(board.content().as_ref().map(|c| c.text()), Some("hello"));
    assert!(snap_selections(&rt.frame_snapshot(0.0), "field").is_empty());
}

#[test]
fn overflowing_single_line_scroll_and_field_selection_rects_stay_invariant_under_field_menu() {
    struct State { edit: TextEdit, menu: Option<FieldMenuRequest>, rects: RefCell<Vec<[f32; 4]>> }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        *s.rects.borrow_mut() = cx.field_selection_rects("field");
        let mut root = col().size(400.0, 260.0)
            .child(text_input(&s.edit, TextStyle::new(14.0, 400.0)).key("field").single_line()
                .on_edit(|s: &mut State| &mut s.edit).size(140.0, 32.0))
            .child(el().key("other").role("button").size(80.0, 28.0).focusable(true));
        if let Some(req) = &s.menu {
            root = root.child(col().key("field-menu").role("menu").focus_group().absolute(req.point().x, req.point().y)
                .modal_tx(true, |s: &mut State, tx: &mut Tx| { s.menu = None; tx.resolve_field_menu(None); })
                .child(el().key("fm-copy").role("menuitem").size(100.0, 24.0).focusable(true)));
        }
        root
    }

    let len = "abcdefghij".len() * 16;
    let spec = AppSpec::new("field-menu-scroll", (400.0, 260.0), || State {
        edit: TextEdit::new(&"abcdefghij".repeat(16)), menu: None, rects: RefCell::new(Vec::new()),
    }, view);
    let mut rt = App::new(spec)
        .on_field_menu(|s: &mut State, req: FieldMenuRequest, _| s.menu = Some(req))
        .headless_runtime((400.0, 260.0), Env::new(true, 1.0));
    rt.core_mut().host.force_field_menu_fallback = true;
    rt.window_focus(true);
    rt.frame(0.0);

    focus_key(&mut rt, "field");
    rt.update(|s, _| s.edit.set_selection(len - 10, len));
    rt.frame(0.0);
    rt.frame(0.0);
    let scroll_before = elem(&rt, "field").single_line_scroll;
    let rects_before = rt.state.rects.borrow().clone();
    let snap_before = snap_selections(&rt.frame_snapshot(0.0), "field");
    assert!(scroll_before > 100.0 && rects_before.len() == 1 && snap_before.len() == 1);

    rt.key(KeyEvent::from(Key::ContextMenu));
    rt.frame(0.0);
    rt.frame(0.0);
    let info_open = elem(&rt, "field");
    assert!(!info_open.focused && info_open.edit_range == Some([len - 10, len]));
    assert!(approx(info_open.single_line_scroll, scroll_before, 0.5));
    assert!(rt.state.rects.borrow().len() == 1 && approx_rect(rt.state.rects.borrow()[0], rects_before[0], 0.5));
    assert!(approx_rect(snap_selections(&rt.frame_snapshot(0.0), "field")[0].0, snap_before[0].0, 0.5));

    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.0);
    click(&mut rt, "other");
    rt.frame(0.0);
    assert_eq!((elem(&rt, "field").single_line_scroll, elem(&rt, "field").edit_range), (0.0, None));
    assert!(rt.state.rects.borrow().is_empty());
}

#[test]
fn dialog_listbox_front_dialog_and_pane_scoped_modals_isolate_held_selection() {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Overlay { None, Dialog, Listbox, DialogWithMenu, ScopedPaneMenu }
    struct State { bg: TextEdit, dlg: TextEdit, overlay: Overlay }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut pane_a = col().key("pane-a").size(220.0, 220.0).child(
            text_input(&s.bg, TextStyle::new(14.0, 400.0)).key("bg-field").on_edit(|s: &mut State| &mut s.bg).size(200.0, 32.0),
        );
        if s.overlay == Overlay::ScopedPaneMenu {
            pane_a = pane_a.child(col().key("pane-menu").role("menu").focus_group().absolute(10.0, 40.0)
                .modal(true, |s: &mut State| s.overlay = Overlay::None).modal_scope("pane-a")
                .child(el().key("pane-mi").role("menuitem").size(100.0, 24.0).focusable(true)));
        }
        let pane_b = col().key("pane-b").size(160.0, 220.0)
            .child(el().key("pane-b-btn").role("button").size(120.0, 28.0).focusable(true));
        let mut root = row().size(400.0, 260.0).child(pane_a).child(pane_b);
        match s.overlay {
            Overlay::Dialog | Overlay::DialogWithMenu => {
                root = root.child(col().key("dlg").role("dialog").absolute(40.0, 20.0).size(240.0, 140.0)
                    .modal(true, |s: &mut State| s.overlay = Overlay::None)
                    .child(text_input(&s.dlg, TextStyle::new(14.0, 400.0)).key("dlg-field").on_edit(|s: &mut State| &mut s.dlg).size(200.0, 32.0))
                    .child(el().key("dlg-btn").role("button").size(80.0, 24.0).focusable(true)));
                if s.overlay == Overlay::DialogWithMenu {
                    root = root.child(col().key("dlg-menu").role("menu").focus_group().absolute(60.0, 70.0)
                        .modal(true, |s: &mut State| s.overlay = Overlay::Dialog)
                        .child(el().key("dlg-mi").role("menuitem").size(100.0, 24.0).focusable(true)));
                }
            }
            Overlay::Listbox => {
                root = root.child(col().key("lb").role("listbox").focus_group().absolute(40.0, 40.0).size(160.0, 90.0)
                    .modal(true, |s: &mut State| s.overlay = Overlay::None)
                    .child(el().key("lb-opt").role("option").size(120.0, 24.0).focusable(true)));
            }
            Overlay::None | Overlay::ScopedPaneMenu => {}
        }
        root
    }

    let mut rt = Runtime::new(
        State { bg: TextEdit::new("background text"), dlg: TextEdit::new("dialog text"), overlay: Overlay::None },
        view, (400.0, 260.0), Env::new(true, 1.0),
    );
    rt.window_focus(true);
    rt.frame(0.0);

    for ov in [Overlay::Dialog, Overlay::Listbox] {
        rt.update(|s, tx| { s.overlay = Overlay::None; tx.instant(); });
        rt.frame(0.0);
        focus_key(&mut rt, "bg-field");
        rt.update(|s, _| s.bg.set_selection(0, 10));
        rt.frame(0.0);
        rt.update(|s, tx| { s.overlay = ov; tx.instant(); });
        rt.frame(0.0);
        assert!(snap_selections(&rt.frame_snapshot(0.0), "bg-field").is_empty() && elem(&rt, "bg-field").edit_range.is_none());
    }

    rt.update(|s, tx| { s.overlay = Overlay::Dialog; tx.instant(); });
    rt.frame(0.0);
    focus_key(&mut rt, "dlg-field");
    rt.update(|s, _| s.dlg.set_selection(0, 6));
    rt.frame(0.0);
    rt.update(|s, tx| { s.overlay = Overlay::DialogWithMenu; tx.instant(); });
    rt.frame(0.0);
    let snap = rt.frame_snapshot(0.0);
    assert_eq!((snap_selections(&snap, "dlg-field").len(), snap_selections(&snap, "bg-field").len()), (1, 0));
    assert_eq!((elem(&rt, "dlg-field").edit_range, elem(&rt, "bg-field").edit_range), (Some([0, 6]), None));

    rt.update(|s, tx| { s.overlay = Overlay::None; tx.instant(); });
    rt.frame(0.0);
    focus_key(&mut rt, "bg-field");
    rt.update(|s, _| s.bg.set_selection(0, 10));
    rt.frame(0.0);
    rt.update(|s, tx| { s.overlay = Overlay::ScopedPaneMenu; tx.instant(); });
    rt.frame(0.0);
    assert_eq!(snap_selections(&rt.frame_snapshot(0.0), "bg-field").len(), 1);
    click(&mut rt, "pane-b-btn");
    assert!(snap_selections(&rt.frame_snapshot(0.0), "bg-field").is_empty() && elem(&rt, "bg-field").edit_range.is_none());
}

#[test]
fn secondary_multi_selections_apply_inactive_foreground_ink_under_field_menu() {
    struct State { edit: TextEdit, menu_open: bool }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().size(320.0, 160.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("field")
                .color(Color { r: 0.85, g: 0.85, b: 0.85, a: 1.0 })
                .selection_style(SelectionStyle::new(ACTIVE_BG).ink(ACTIVE_INK).inactive(INACTIVE_BG, Some(INACTIVE_INK)))
                .on_edit(|s: &mut State| &mut s.edit)
                .size(240.0, 32.0),
        );
        if s.menu_open {
            root = root.child(col().key("menu").role("menu").focus_group().absolute(10.0, 50.0)
                .modal(true, |s: &mut State| s.menu_open = false)
                .child(el().key("mi").role("menuitem").size(100.0, 24.0).focusable(true)));
        }
        root
    }

    let mut rt = Runtime::new(State { edit: TextEdit::new("hello world"), menu_open: false }, view, (320.0, 160.0), Env::new(true, 1.0));
    rt.window_focus(true);
    rt.frame(0.0);

    // 1. Primary (0..5) + secondary (6..11) both receive active ink when focused, inactive ink under menu.
    focus_key(&mut rt, "field");
    rt.update(|s, _| { s.edit.set_selection(0, 5); s.edit.add_selection(6, 11); });
    rt.frame(0.0);
    let active = rt.frame_snapshot(0.0);
    assert_eq!(snap_selections(&active, "field").len(), 2);
    let runs_active = snap_text_runs(&active, "field");
    assert!(runs_active.iter().any(|(t, c)| t == "hello" && approx_color(*c, ACTIVE_INK)), "primary active ink: {runs_active:?}");
    assert!(runs_active.iter().any(|(t, c)| t == "world" && approx_color(*c, ACTIVE_INK)), "secondary active ink: {runs_active:?}");

    rt.update(|s, _| s.menu_open = true);
    rt.frame(0.0);
    let open = rt.frame_snapshot(0.0);
    let sels = snap_selections(&open, "field");
    assert_eq!((sels.len(), snap_carets(&open)), (2, 0));
    assert!(sels.iter().all(|(_, c)| approx_color(*c, INACTIVE_BG)));
    let runs_open = snap_text_runs(&open, "field");
    assert!(runs_open.iter().any(|(t, c)| t == "hello" && approx_color(*c, INACTIVE_INK)), "primary inactive ink: {runs_open:?}");
    assert!(runs_open.iter().any(|(t, c)| t == "world" && approx_color(*c, INACTIVE_INK)), "secondary inactive ink: {runs_open:?}");

    // 2. Collapsed primary caret + secondary selection (6..11) still applies inactive ink under menu.
    rt.update(|s, _| s.menu_open = false);
    rt.frame(0.0);
    focus_key(&mut rt, "field");
    rt.update(|s, _| { s.edit.set_caret(0); s.edit.add_selection(6, 11); });
    rt.frame(0.0);
    rt.update(|s, _| s.menu_open = true);
    rt.frame(0.0);
    let sec_only = rt.frame_snapshot(0.0);
    assert_eq!((snap_selections(&sec_only, "field").len(), snap_carets(&sec_only)), (1, 0));
    let runs_sec = snap_text_runs(&sec_only, "field");
    assert!(runs_sec.iter().any(|(t, c)| t == "world" && approx_color(*c, INACTIVE_INK)), "secondary-only inactive ink: {runs_sec:?}");
}

#[test]
fn simultaneous_independent_pane_menus_keep_only_focused_pane_selection() {
    struct State { a: TextEdit, b: TextEdit, menu_a: bool, menu_b: bool }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut pane_a = col().key("pane-a").size(200.0, 200.0).child(
            text_input(&s.a, TextStyle::new(14.0, 400.0)).key("field-a").on_edit(|s: &mut State| &mut s.a).size(180.0, 32.0),
        );
        if s.menu_a {
            pane_a = pane_a.child(col().key("menu-a").role("menu").focus_group().absolute(10.0, 40.0)
                .modal(true, |s: &mut State| s.menu_a = false).modal_scope("pane-a")
                .child(el().key("mi-a").role("menuitem").size(100.0, 24.0).focusable(true)));
        }
        let mut pane_b = col().key("pane-b").size(200.0, 200.0).child(
            text_input(&s.b, TextStyle::new(14.0, 400.0)).key("field-b").on_edit(|s: &mut State| &mut s.b).size(180.0, 32.0),
        );
        if s.menu_b {
            pane_b = pane_b.child(col().key("menu-b").role("menu").focus_group().absolute(10.0, 40.0)
                .modal(true, |s: &mut State| s.menu_b = false).modal_scope("pane-b")
                .child(el().key("mi-b").role("menuitem").size(100.0, 24.0).focusable(true)));
        }
        row().size(420.0, 220.0).child(pane_a).child(pane_b)
    }

    let mut rt = Runtime::new(
        State { a: TextEdit::new("alpha beta"), b: TextEdit::new("gamma delta"), menu_a: false, menu_b: false },
        view, (420.0, 220.0), Env::new(true, 1.0),
    );
    rt.window_focus(true);
    rt.frame(0.0);

    // Open menu-a over field-a in pane A.
    focus_key(&mut rt, "field-a");
    rt.update(|s, _| s.a.set_selection(0, 5));
    rt.frame(0.0);
    rt.update(|s, _| s.menu_a = true);
    rt.frame(0.0);
    let s1 = rt.frame_snapshot(0.0);
    assert_eq!((snap_selections(&s1, "field-a").len(), snap_selections(&s1, "field-b").len()), (1, 0));

    // Focus field-b in pane B and open independent menu-b while menu-a stays open.
    focus_key(&mut rt, "field-b");
    rt.update(|s, _| s.b.set_selection(0, 5));
    rt.frame(0.0);
    rt.update(|s, _| s.menu_b = true);
    rt.frame(0.0);
    let s2 = rt.frame_snapshot(0.0);
    assert_eq!((snap_selections(&s2, "field-a").len(), snap_selections(&s2, "field-b").len()), (0, 1));
    assert_eq!((elem(&rt, "field-a").edit_range, elem(&rt, "field-b").edit_range), (None, Some([0, 5])));

    // Moving focus back into menu-a switches held selection cleanly to field-a only.
    focus_key(&mut rt, "mi-a");
    let s3 = rt.frame_snapshot(0.0);
    assert_eq!((snap_selections(&s3, "field-a").len(), snap_selections(&s3, "field-b").len()), (1, 0));
    assert_eq!((elem(&rt, "field-a").edit_range, elem(&rt, "field-b").edit_range), (Some([0, 5]), None));
}

#[cfg(feature = "cpu-boot")]
#[test]
fn cached_subtree_matches_uncached_pixels_while_field_menu_holds_selection() {
    struct State { edit: TextEdit, menu_open: bool, cached: bool }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut card = col().key("card").size(240.0, 60.0).fill(CARD_BG).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0)).key("field")
                .selection_style(SelectionStyle::new(ACTIVE_BG).ink(ACTIVE_INK).inactive(INACTIVE_BG, Some(INACTIVE_INK)))
                .on_edit(|s: &mut State| &mut s.edit).size(220.0, 32.0),
        );
        if s.cached { card = card.cache(); }
        let mut root = col().size(260.0, 140.0).child(card)
            .child(el().key("other").role("button").size(80.0, 28.0).focusable(true));
        if s.menu_open {
            root = root.child(col().key("menu").role("menu").focus_group().absolute(10.0, 70.0)
                .modal(true, |s: &mut State| s.menu_open = false)
                .child(el().key("mi").role("menuitem").size(100.0, 24.0).focusable(true)));
        }
        root
    }

    let make = |cached: bool| {
        let mut rt = Runtime::new(State { edit: TextEdit::new("hello world"), menu_open: false, cached }, view, (260.0, 140.0), Env::new(true, 1.0));
        rt.window_focus(true);
        rt.frame(0.0);
        rt
    };
    let (mut rt_c, mut rt_u) = (make(true), make(false));

    for rt in [&mut rt_c, &mut rt_u] {
        focus_key(rt, "field");
        rt.update(|s, _| s.edit.set_selection(0, 5));
        rt.frame(0.0);
    }
    assert_pixels_eq(&render_cpu(&rt_c, 260, 140), &render_cpu(&rt_u, 260, 140), 260, "focused");

    for rt in [&mut rt_c, &mut rt_u] {
        rt.update(|s, _| s.menu_open = true);
        rt.frame(0.0);
    }
    assert_pixels_eq(&render_cpu(&rt_c, 260, 140), &render_cpu(&rt_u, 260, 140), 260, "menu open");

    for rt in [&mut rt_c, &mut rt_u] {
        rt.update(|s, _| s.menu_open = false);
        rt.frame(0.0);
        focus_key(rt, "other");
    }
    assert_pixels_eq(&render_cpu(&rt_c, 260, 140), &render_cpu(&rt_u, 260, 140), 260, "closed");
}