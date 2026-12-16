use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::mem::size_of;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use crate::clipboard::memory;
use crate::el::FarFromBottomBasis;
use crate::states::{StateAccess, StateRef, States};
use crate::{
    AnyPressHandler, ButtonHandler, ClipboardContent, ClipboardOffer, Color, CopyError,
    CopyImageError, Cx, DragEndHandler, DragItem, DragOutcome, El, Env, GrowthSpec, HighlightLayoutBatch,
    ImageCache, Key, KeyEvent, KeyHandler, LayoutHandler, Mods, Pick, Pixels, PointerButton,
    PointerEvent, RotateEvent, RotateHandler, Runtime, ScrollBoolHandler, ScrollSpec,
    SelectionChange, SelectionChangeHandler, SmartMagnifyHandler, SpellcheckLanguagesHandler,
    TextEdit, TextHighlight, TextLine, TextStyle, Tx, TxHandler, VisibleRowsHandler, col, el, text,
    text_input,
};

struct App {
    visible_ranges: Vec<Range<usize>>,
    visible_rebuild: bool,
    at_bottom: Vec<bool>,
    far: Vec<bool>,
    screen_rects: Vec<[f32; 4]>,
    screen_live_only: bool,
    selection_events: usize,
    rotations: Vec<f32>,
    smart_magnifies: Vec<(f32, f32)>,
    buttons: Vec<PointerButton>,
    drag_ends: Vec<DragOutcome>,
    any_presses: Vec<(PointerButton, f32, f32)>,
    menu_keys: usize,
    langs: Vec<Vec<String>>,
    edit: TextEdit,
    builds: Cell<usize>,
    // Tx completion observations
    copy_results: Vec<Result<(), CopyError>>,
    copy_image_results: Vec<Result<(), CopyImageError>>,
    read_text: Option<String>,
    formats: Vec<String>,
    format_bytes: Option<Option<Vec<u8>>>,
    primary_text: Option<Option<String>>,
    primary_bytes: Option<Option<Vec<u8>>>,
    picked_one: Vec<Option<String>>,
    picked_stacks: Vec<Vec<String>>,
    text_offset: Option<Option<usize>>,
    text_line: Option<Option<TextLine>>,
    highlights: Option<HighlightLayoutBatch>,
    capture_ok: Option<Result<Pixels, String>>,
    capture_err: Option<Result<Pixels, String>>,
    warm_label: String,
}

impl Default for App {
    fn default() -> Self {
        Self {
            visible_ranges: Vec::new(),
            visible_rebuild: false,
            at_bottom: Vec::new(),
            far: Vec::new(),
            screen_rects: Vec::new(),
            screen_live_only: false,
            selection_events: 0,
            rotations: Vec::new(),
            smart_magnifies: Vec::new(),
            buttons: Vec::new(),
            drag_ends: Vec::new(),
            any_presses: Vec::new(),
            menu_keys: 0,
            langs: Vec::new(),
            edit: TextEdit::new("hello world\nsecond line"),
            builds: Cell::new(0),
            copy_results: Vec::new(),
            copy_image_results: Vec::new(),
            read_text: None,
            formats: Vec::new(),
            format_bytes: None,
            primary_text: None,
            primary_bytes: None,
            picked_one: Vec::new(),
            picked_stacks: Vec::new(),
            text_offset: None,
            text_line: None,
            highlights: None,
            capture_ok: None,
            capture_err: None,
            warm_label: "erased warmed transcript line".to_owned(),
        }
    }
}

struct OtherState;

// ── Non-generic widget helpers (no `<S: 'static>`) ───────────────────────────────────────────

fn build_virtual_feed(
    count: usize,
    on_visible: VisibleRowsHandler,
    on_bottom: ScrollBoolHandler,
    on_tail: ScrollBoolHandler,
    margin: f32,
) -> El {
    let rows = col()
        .key("rows")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows_erased(
            count,
            25.0,
            |_, i| Cow::Owned(format!("row-{i}")),
            |_, i| el().h(25.0).w_full().child(text(format!("item {i}"))),
        )
        .on_visible_rows_handler(on_visible);
    col()
        .key("feed")
        .size(200.0, 100.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .on_at_bottom_handler(on_bottom)
        .on_scroll_tail_gap_handler(margin, on_tail)
        .child(rows)
}

fn build_gesture_pad(
    on_rotate: RotateHandler,
    on_smart: SmartMagnifyHandler,
    on_button: ButtonHandler,
    on_any: AnyPressHandler,
    on_menu: KeyHandler,
) -> El {
    el().key("pad")
        .size(200.0, 120.0)
        .on_rotate_handler(on_rotate)
        .on_smart_magnify_handler(on_smart)
        .on_button_handler(on_button)
        .on_any_press_handler(on_any)
        .on_menu_bar_key_handler(on_menu)
}

fn build_screen_watched(on_screen: LayoutHandler) -> El {
    col()
        .size(200.0, 120.0)
        .child(el().key("box").size(80.0, 40.0).on_screen_layout_handler(on_screen))
}

fn build_selectable_panel(on_sel: SelectionChangeHandler) -> El {
    col()
        .key("panel")
        .size(240.0, 80.0)
        .selection_group(true)
        .on_selection_change_handler(on_sel)
        .child(text("selectable words here").selectable(true).font(TextStyle::new(14.0, 400.0)))
}

fn attach_drag_end(target: El, on_end: DragEndHandler) -> El {
    target.on_drag_end_handler(on_end)
}

fn attach_growth_settled(target: El, on_settled: TxHandler) -> El {
    target.on_growth_settled_handler(on_settled)
}

fn queue_all_picks_erased(tx: &mut Tx, record_one: fn(&mut App, Option<String>), record_stack: fn(&mut App, Vec<String>)) {
    let to_key = |p: Option<crate::Picked>| p.and_then(|v| v.key().map(str::to_owned));
    let to_keys = |v: Vec<crate::Picked>| v.into_iter().filter_map(|p| p.key().map(str::to_owned)).collect();

    tx.element_at_erased(25.0, 25.0, move |s, p, _| {
        if let Some(app) = s.cast::<App>() { record_one(app, to_key(p)); }
    });
    tx.element_at_with_erased(25.0, 25.0, Pick::default(), move |s, p, _| {
        if let Some(app) = s.cast::<App>() { record_one(app, to_key(p)); }
    });
    tx.element_at_in_erased("board", 25.0, 25.0, move |s, p, _| {
        if let Some(app) = s.cast::<App>() { record_one(app, to_key(p)); }
    });
    tx.element_at_in_with_erased("missing", 25.0, 25.0, Pick::default(), move |s, p, _| {
        if let Some(app) = s.cast::<App>() { record_one(app, to_key(p)); }
    });
    tx.elements_at_erased(25.0, 25.0, move |s, v, _| {
        if let Some(app) = s.cast::<App>() { record_stack(app, to_keys(v)); }
    });
    tx.elements_at_with_erased(25.0, 25.0, Pick::default(), move |s, v, _| {
        if let Some(app) = s.cast::<App>() { record_stack(app, to_keys(v)); }
    });
    tx.elements_at_in_erased("board", 25.0, 25.0, move |s, v, _| {
        if let Some(app) = s.cast::<App>() { record_stack(app, to_keys(v)); }
    });
    tx.elements_at_in_with_erased("missing", 25.0, 25.0, Pick::default(), move |s, v, _| {
        if let Some(app) = s.cast::<App>() { record_stack(app, to_keys(v)); }
    });
}

fn queue_text_queries_erased(tx: &mut Tx, x: f32, y: f32, byte: usize) {
    tx.text_offset_at_erased("field", x, y, |s, offset, _| {
        if let Some(app) = s.cast::<App>() { app.text_offset = Some(offset); }
    });
    tx.text_line_erased("field", byte, |s, line, _| {
        if let Some(app) = s.cast::<App>() { app.text_line = Some(line); }
    });
}

fn queue_clipboard_reads_erased(tx: &mut Tx, mime: &str) {
    tx.read_clipboard_erased(|s, content, _| {
        if let Some(app) = s.cast::<App>() { app.read_text = Some(content.text().to_owned()); }
    });
    tx.clipboard_formats_erased(|s, fmts, _| {
        if let Some(app) = s.cast::<App>() { app.formats = fmts; }
    });
    tx.read_clipboard_format_erased(mime, |s, bytes, _| {
        if let Some(app) = s.cast::<App>() { app.format_bytes = Some(bytes); }
    });
    tx.read_primary_selection_erased(|s, text, _| {
        if let Some(app) = s.cast::<App>() { app.primary_text = Some(text); }
    });
    tx.read_primary_selection_format_erased(mime, |s, bytes, _| {
        if let Some(app) = s.cast::<App>() { app.primary_bytes = Some(bytes); }
    });
}

fn queue_prepare_erased(tx: &mut Tx, size: Option<(f32, f32)>) {
    tx.prepare_text_erased(
        |state: StateRef<'_>, _cx: &mut Cx<()>| {
            let Some(app) = state.cast::<App>() else { return el(); };
            el().size(200.0, 80.0).child(text(app.warm_label.clone()))
        },
        size,
    );
}

// ── Tests ────────────────────────────────────────────────────────────────────────────────────

#[test]
fn size_and_single_rc_invariants() {
    assert_eq!(size_of::<El>(), 160);
    assert!(size_of::<Tx>() <= 400);
    let rc_size = size_of::<Rc<dyn Fn()>>();
    assert_eq!(size_of::<VisibleRowsHandler>(), rc_size);
    assert_eq!(size_of::<ScrollBoolHandler>(), rc_size);
    assert_eq!(size_of::<SelectionChangeHandler>(), rc_size);
    assert_eq!(size_of::<RotateHandler>(), rc_size);
    assert_eq!(size_of::<SmartMagnifyHandler>(), rc_size);
    assert_eq!(size_of::<ButtonHandler>(), rc_size);
    assert_eq!(size_of::<DragEndHandler>(), rc_size);
    assert_eq!(size_of::<AnyPressHandler>(), rc_size);
    assert_eq!(size_of::<SpellcheckLanguagesHandler>(), rc_size);
}

#[test]
fn setters_move_rc_directly_without_extra_allocation() {
    let vis = VisibleRowsHandler::any(|_| false);
    let bottom = ScrollBoolHandler::any(|_| true);
    let far = ScrollBoolHandler::any(|_| false);
    let far_under = ScrollBoolHandler::any(|_| true);
    let tail = ScrollBoolHandler::any(|_| false);
    let screen = LayoutHandler::any(|_, _| {});
    let sel = SelectionChangeHandler::any(|_, _| {});
    let rot = RotateHandler::any(|_, _| true);
    let smart = SmartMagnifyHandler::any(|_, _, _| true);
    let btn = ButtonHandler::any(|_, _| true);
    let drag_end = DragEndHandler::any(|_, _| {});
    let any_press = AnyPressHandler::any(|_, _, _| {});
    let menu = KeyHandler::any(|_, _| true);
    let langs = SpellcheckLanguagesHandler::any(|_, _| {});
    let settled = TxHandler::any(|_| {});

    let e = el()
        .on_visible_rows_handler(vis.clone())
        .on_at_bottom_handler(bottom.clone())
        .on_far_from_bottom_handler(120.0, far.clone())
        .on_screen_layout_handler(screen.clone())
        .on_selection_change_handler(sel.clone())
        .on_rotate_handler(rot.clone())
        .on_smart_magnify_handler(smart.clone())
        .on_button_handler(btn.clone())
        .on_drag_end_handler(drag_end.clone())
        .on_any_press_handler(any_press.clone())
        .on_menu_bar_key_handler(menu.clone())
        .on_spellcheck_languages_handler(langs.clone());
    let e = attach_growth_settled(e, settled.clone());

    assert!(Rc::ptr_eq(e.handlers.on_visible_rows.as_ref().unwrap(), &vis.0));
    #[cfg(debug_assertions)]
    assert!(e.handlers.sites.visible_rows.is_some());
    assert!(Rc::ptr_eq(e.handlers.on_at_bottom.as_ref().unwrap(), &bottom.0));
    let (min, basis, f) = e.handlers.on_far_from_bottom.as_ref().unwrap();
    assert_eq!(*min, 120.0);
    assert_eq!(*basis, FarFromBottomBasis::Viewport);
    assert!(Rc::ptr_eq(f, &far.0));
    assert!(Rc::ptr_eq(e.handlers.on_screen_layout.as_ref().unwrap(), &screen.0));
    assert!(Rc::ptr_eq(e.handlers.on_selection_change.as_ref().unwrap(), &sel.0));
    let g = e.handlers.gestures.as_ref().unwrap();
    assert!(Rc::ptr_eq(g.rotate.as_ref().unwrap(), &rot.0));
    assert!(Rc::ptr_eq(g.smart_magnify.as_ref().unwrap(), &smart.0));
    assert!(Rc::ptr_eq(g.button.as_ref().unwrap(), &btn.0));
    assert!(Rc::ptr_eq(e.handlers.on_drag_end.as_ref().unwrap(), &drag_end.0));
    assert!(Rc::ptr_eq(e.handlers.on_any_press.as_ref().unwrap(), &any_press.0));
    assert!(Rc::ptr_eq(e.handlers.menu_bar_key.as_ref().unwrap(), &menu.0));
    assert!(Rc::ptr_eq(e.handlers.on_spellcheck_languages.as_ref().unwrap(), &langs.0));
    assert!(Rc::ptr_eq(e.handlers.on_growth_settled.as_ref().unwrap(), &settled.0));

    let e2 = el().on_far_from_bottom_under_handler(80.0, "pane", far_under.clone());
    let (min2, basis2, f2) = e2.handlers.on_far_from_bottom.as_ref().unwrap();
    assert_eq!(*min2, 80.0);
    assert_eq!(*basis2, FarFromBottomBasis::Frame(Rc::from("pane")));
    assert!(Rc::ptr_eq(f2, &far_under.0));

    // Negative and NaN tail-gap margins clamp to 0.0 and use Fixed basis.
    for raw in [-10.0_f32, f32::NAN] {
        let e3 = el().on_scroll_tail_gap_handler(raw, tail.clone());
        let (margin, basis3, f3) = e3.handlers.on_far_from_bottom.as_ref().unwrap();
        assert_eq!(*margin, 0.0);
        assert_eq!(*basis3, FarFromBottomBasis::Fixed);
        assert!(Rc::ptr_eq(f3, &tail.0));
    }
}

#[test]
fn all_handle_constructors_call_ptr_eq_and_debug() {
    let mut app = App::default();
    let mut tx = Tx::default();
    let log = Rc::new(RefCell::new(Vec::<&'static str>::new()));

    // VisibleRowsHandler
    let v1 = VisibleRowsHandler::new(|s: &mut App, r| { s.visible_ranges.push(r); true });
    assert!(v1.ptr_eq(&v1.clone()));
    assert!(!v1.ptr_eq(&VisibleRowsHandler::any(|_| false)));
    assert!(format!("{v1:?}").contains("VisibleRowsHandler"));
    assert!(v1.call(StateAccess::new(States::one(&mut app)), 1..4));
    let l = Rc::clone(&log);
    assert!(!VisibleRowsHandler::any(move |_| { l.borrow_mut().push("v_any"); false }).call(StateAccess::new(States::one(&mut app)), 0..1));
    assert!(VisibleRowsHandler::from_erased(|s, r| { s.downcast::<App>().visible_ranges.push(r); true }).call(StateAccess::new(States::one(&mut app)), 2..5));
    assert_eq!(app.visible_ranges, [1..4, 2..5]);

    // ScrollBoolHandler
    let sb = ScrollBoolHandler::new(|s: &mut App, b| { s.at_bottom.push(b); b });
    assert!(sb.ptr_eq(&sb.clone()));
    assert!(format!("{sb:?}").contains("ScrollBoolHandler"));
    assert!(sb.call(StateAccess::new(States::one(&mut app)), true));
    assert!(!ScrollBoolHandler::any(|_| false).call(StateAccess::new(States::one(&mut app)), false));
    assert!(ScrollBoolHandler::from_erased(|s, b| { s.downcast::<App>().at_bottom.push(b); true }).call(StateAccess::new(States::one(&mut app)), false));
    assert_eq!(app.at_bottom, [true, false]);

    // RotateHandler
    let rh = RotateHandler::new(|s: &mut App, ev, _| { s.rotations.push(ev.degrees); true });
    assert!(rh.ptr_eq(&rh.clone()));
    assert!(format!("{rh:?}").contains("RotateHandler"));
    assert!(rh.call(StateAccess::new(States::one(&mut app)), RotateEvent::new(12.5), &mut tx));
    assert!(!RotateHandler::any(|_, _| false).call(StateAccess::new(States::one(&mut app)), RotateEvent::new(1.0), &mut tx));
    assert!(RotateHandler::from_erased(|s, ev, _| { s.downcast::<App>().rotations.push(ev.degrees); true }).call(StateAccess::new(States::one(&mut app)), RotateEvent::new(-4.0), &mut tx));
    assert_eq!(app.rotations, [12.5, -4.0]);

    // SmartMagnifyHandler
    let sm = SmartMagnifyHandler::new(|s: &mut App, x, y, _| { s.smart_magnifies.push((x, y)); true });
    assert!(sm.ptr_eq(&sm.clone()));
    assert!(format!("{sm:?}").contains("SmartMagnifyHandler"));
    assert!(sm.call(StateAccess::new(States::one(&mut app)), 3.0, 4.0, &mut tx));
    assert!(!SmartMagnifyHandler::any(|_, _, _| false).call(StateAccess::new(States::one(&mut app)), 0.0, 0.0, &mut tx));
    assert!(SmartMagnifyHandler::from_erased(|s, x, y, _| { s.downcast::<App>().smart_magnifies.push((x, y)); true }).call(StateAccess::new(States::one(&mut app)), 5.0, 6.0, &mut tx));
    assert_eq!(app.smart_magnifies, [(3.0, 4.0), (5.0, 6.0)]);

    // ButtonHandler
    let bh = ButtonHandler::new(|s: &mut App, b, _| { s.buttons.push(b); true });
    assert!(bh.ptr_eq(&bh.clone()));
    assert!(format!("{bh:?}").contains("ButtonHandler"));
    assert!(bh.call(StateAccess::new(States::one(&mut app)), PointerButton::Back, &mut tx));
    assert!(!ButtonHandler::any(|_, _| false).call(StateAccess::new(States::one(&mut app)), PointerButton::Middle, &mut tx));
    assert!(ButtonHandler::from_erased(|s, b, _| { s.downcast::<App>().buttons.push(b); true }).call(StateAccess::new(States::one(&mut app)), PointerButton::Forward, &mut tx));
    assert_eq!(app.buttons, [PointerButton::Back, PointerButton::Forward]);

    // DragEndHandler
    let de = DragEndHandler::new(|s: &mut App, o, _| s.drag_ends.push(o));
    assert!(de.ptr_eq(&de.clone()));
    assert!(format!("{de:?}").contains("DragEndHandler"));
    de.call(StateAccess::new(States::one(&mut app)), DragOutcome::Cancelled, &mut tx);
    DragEndHandler::any(|_, _| {}).call(StateAccess::new(States::one(&mut app)), DragOutcome::Cancelled, &mut tx);
    DragEndHandler::from_erased(|s, o, _| s.downcast::<App>().drag_ends.push(o)).call(StateAccess::new(States::one(&mut app)), DragOutcome::Copied, &mut tx);
    assert_eq!(app.drag_ends, [DragOutcome::Cancelled, DragOutcome::Copied]);

    // AnyPressHandler
    let pe = { let mut _v = PointerEvent::default(); _v.x = 7.0; _v.y = 8.0; _v.w = 20.0; _v.h = 20.0; _v.window_x = 7.0; _v.window_y = 8.0; _v };
    let ap = AnyPressHandler::new(|s: &mut App, b, p, _| s.any_presses.push((b, p.x, p.y)));
    assert!(ap.ptr_eq(&ap.clone()));
    assert!(format!("{ap:?}").contains("AnyPressHandler"));
    ap.call(StateAccess::new(States::one(&mut app)), PointerButton::Primary, pe, &mut tx);
    AnyPressHandler::any(|_, _, _| {}).call(StateAccess::new(States::one(&mut app)), PointerButton::Primary, pe, &mut tx);
    AnyPressHandler::from_erased(|s, b, p, _| s.downcast::<App>().any_presses.push((b, p.x, p.y))).call(StateAccess::new(States::one(&mut app)), PointerButton::Secondary, pe, &mut tx);
    assert_eq!(app.any_presses, [(PointerButton::Primary, 7.0, 8.0), (PointerButton::Secondary, 7.0, 8.0)]);

    // SpellcheckLanguagesHandler
    let sl = SpellcheckLanguagesHandler::new(|s: &mut App, tags, _| s.langs.push(tags));
    assert!(sl.ptr_eq(&sl.clone()));
    assert!(format!("{sl:?}").contains("SpellcheckLanguagesHandler"));
    sl.call(StateAccess::new(States::one(&mut app)), vec!["en-US".into()], &mut tx);
    SpellcheckLanguagesHandler::any(|_, _| {}).call(StateAccess::new(States::one(&mut app)), vec![], &mut tx);
    SpellcheckLanguagesHandler::from_erased(|s, tags, _| s.downcast::<App>().langs.push(tags)).call(StateAccess::new(States::one(&mut app)), vec!["de-DE".into()], &mut tx);
    assert_eq!(app.langs, [vec!["en-US".to_owned()], vec!["de-DE".to_owned()]]);

    // SelectionChangeHandler debug / ptr_eq
    let sc = SelectionChangeHandler::new(|s: &mut App, _: &SelectionChange, _| s.selection_events += 1);
    assert!(sc.ptr_eq(&sc.clone()));
    assert!(format!("{sc:?}").contains("SelectionChangeHandler"));
    assert_eq!(*log.borrow(), ["v_any"]);
}

#[test]
#[should_panic(expected = "different state type")]
fn new_constructor_panics_on_state_mismatch() {
    let mut wrong = OtherState;
    let h = ScrollBoolHandler::new(|_: &mut App, _| true);
    let _ = h.call(StateAccess::new(States::one(&mut wrong)), true);
}

#[test]
fn runtime_scroll_and_visible_rows_handlers_delegate_and_respect_rebuild_flag() {
    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.builds.set(s.builds.get() + 1);
        build_virtual_feed(
            40,
            VisibleRowsHandler::new(|s: &mut App, r| {
                s.visible_ranges.push(r);
                s.visible_rebuild
            }),
            ScrollBoolHandler::new(|s: &mut App, at| {
                s.at_bottom.push(at);
                false
            }),
            ScrollBoolHandler::new(|s: &mut App, far| {
                s.far.push(far);
                false
            }),
            100.0,
        )
    }

    let mut rt = Runtime::new(App::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let builds_after_first = rt.state.builds.get();
    rt.frame(1.0 / 60.0);
    // Initial on_at_bottom and on_scroll_tail_gap returned false -> zero extra view builds.
    assert_eq!(rt.state.builds.get(), builds_after_first);
    assert!(!rt.state.visible_ranges.is_empty());
    assert_eq!(rt.state.at_bottom, [false]);
    assert_eq!(rt.state.far, [true]);

    // Scroll to the very bottom -> both observers report flip.
    rt.update(|_, tx| tx.scroll_to_instant("feed", 0.0, 900.0));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.at_bottom, [false, true]);
    assert_eq!(rt.state.far, [true, false]);
    assert!(rt.state.visible_ranges.last().unwrap().end >= 40);
}

#[test]
fn runtime_far_from_bottom_and_under_handlers() {
    fn view(_: &App, _: &mut Cx<App>) -> El {
        col().key("pane").size(200.0, 150.0).child(
            col()
                .key("scroll")
                .size(200.0, 100.0)
                .scroll(ScrollSpec::stick_bottom())
                .on_far_from_bottom_under_handler(
                    100.0,
                    "pane",
                    ScrollBoolHandler::new(|s: &mut App, far| {
                        s.far.push(far);
                        true
                    }),
                )
                .child(el().w_full().h(1000.0)),
        )
    }

    let mut rt = Runtime::new(App::default(), view, (200.0, 150.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.far, [false]);

    // 120 pt above bottom (< 150 pt pane height) -> still not far.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 780.0));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.far, [false]);

    // 250 pt above bottom (> 150 pt pane height) -> far!
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 650.0));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.far, [false, true]);
}

#[test]
fn runtime_screen_layout_handler_delivers_tx_and_live_only() {
    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.builds.set(s.builds.get() + 1);
        build_screen_watched(LayoutHandler::new(|s: &mut App, rect, tx| {
            s.screen_rects.push(rect);
            if s.screen_live_only {
                tx.live_only();
            }
        }))
    }

    let mut rt = Runtime::new(
        App { screen_live_only: true, ..App::default() },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.set_window_origin((10.0, 20.0));
    rt.frame(0.0);
    let builds_after_mount = rt.state.builds.get();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.screen_rects, [[10.0, 20.0, 80.0, 40.0]]);
    assert_eq!(rt.state.builds.get(), builds_after_mount, "live_only skips view rebuild");

    assert!(rt.set_window_origin((50.0, 70.0)));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.screen_rects.last(), Some(&[50.0, 70.0, 80.0, 40.0]));
    assert_eq!(rt.state.builds.get(), builds_after_mount);
}

#[test]
fn runtime_selection_change_gesture_button_any_press_and_menu_bar_handlers() {
    fn view(_: &App, _: &mut Cx<App>) -> El {
        build_gesture_pad(
            RotateHandler::new(|s: &mut App, ev, _| {
                s.rotations.push(ev.degrees);
                true
            }),
            SmartMagnifyHandler::new(|s: &mut App, x, y, _| {
                s.smart_magnifies.push((x, y));
                true
            }),
            ButtonHandler::new(|s: &mut App, b, _| {
                s.buttons.push(b);
                b == PointerButton::Back
            }),
            AnyPressHandler::new(|s: &mut App, b, p, _| {
                s.any_presses.push((b, p.x, p.y));
            }),
            KeyHandler::new(|s: &mut App, ev, _| {
                if ev.key == Key::Function(10) {
                    s.menu_keys += 1;
                    true
                } else {
                    false
                }
            }),
        )
    }

    let mut rt = Runtime::new(App::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.rotate_event(RotateEvent::new(22.0).at(40.0, 30.0));
    rt.smart_magnify(40.0, 30.0);
    rt.button_down(40.0, 30.0, PointerButton::Back);
    rt.button_up(40.0, 30.0, PointerButton::Back);
    rt.key(KeyEvent { key: Key::Function(10), mods: Mods::default() });
    rt.frame(0.0);

    assert_eq!(rt.state.rotations, [22.0]);
    assert_eq!(rt.state.smart_magnifies, [(40.0, 30.0)]);
    assert_eq!(rt.state.buttons, [PointerButton::Back]);
    assert_eq!(rt.state.any_presses, [(PointerButton::Back, 40.0, 30.0)]);
    assert_eq!(rt.state.menu_keys, 1);

    // SelectionChangeHandler end-to-end inside a selection group.
    fn sel_view(_: &App, _: &mut Cx<App>) -> El {
        build_selectable_panel(SelectionChangeHandler::new(|s: &mut App, change, _| {
            if change.started() {
                s.selection_events += 1;
            }
        }))
    }
    let mut srt = Runtime::new(App::default(), sel_view, (240.0, 80.0), Env::new(true, 1.0));
    srt.frame(0.0);
    srt.pointer_down(4.0, 8.0);
    srt.pointer_move(120.0, 8.0);
    srt.pointer_up(120.0, 8.0);
    srt.frame(0.0);
    assert!(srt.state.selection_events >= 1);
}

#[test]
fn runtime_drag_end_handler_fires_on_finish() {
    fn view(_: &App, _: &mut Cx<App>) -> El {
        let item = el()
            .key("file")
            .size(100.0, 40.0)
            .drag_out(|_: &App| Some(DragItem::new().file("/tmp/demo.txt")));
        col().size(200.0, 100.0).child(attach_drag_end(
            item,
            DragEndHandler::new(|s: &mut App, outcome, _| s.drag_ends.push(outcome)),
        ))
    }

    let mut rt = Runtime::new(App::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(10.0, 10.0);
    rt.pointer_down(10.0, 10.0);
    rt.pointer_move(12.0 + crate::drag_out::DRAG_THRESHOLD, 10.0);
    let start = rt.take_drag_out().expect("drag-out started");
    rt.drag_end_sink().borrow_mut().push((start.path, DragOutcome::Moved));
    rt.frame(0.0);
    assert_eq!(rt.state.drag_ends, [DragOutcome::Moved]);
}

#[test]
fn runtime_tx_clipboard_erased_completions() {
    fn view(_: &App, _: &mut Cx<App>) -> El { el() }

    let board = memory();
    let mut rt = Runtime::new(App::default(), view, (120.0, 80.0), Env::default());
    rt.use_clipboard(&board);
    rt.frame(0.0);

    // copy_then_erased
    rt.update(|_, tx| {
        tx.copy_then_erased("plain copy", |s, res, _| {
            assert!(s.cast::<OtherState>().is_none());
            assert!(res.is_ok());
        });
    });
    rt.frame(0.0);

    rt.update(|_, tx| {
        tx.copy_then_erased("hello clipboard", |s, res, _| {
            s.downcast::<App>().copy_results.push(res);
        });
    });
    rt.frame(0.0);
    assert_eq!(rt.state.copy_results, [Ok(())]);

    // copy_rich_then_erased
    rt.update(|_, tx| {
        let rich = ClipboardContent::new("rich text").with_html("<b>rich</b>");
        tx.copy_rich_then_erased(rich, |s, res, _| {
            s.downcast::<App>().copy_results.push(res);
        });
    });
    rt.frame(0.0);
    assert_eq!(rt.state.copy_results, [Ok(()), Ok(())]);

    // copy_formats_then_erased + all read_*_erased / clipboard_formats_erased
    rt.update(|_, tx| {
        let offer = ClipboardOffer::new()
            .mime("application/x-rune-test", b"xyz".to_vec())
            .text("offer text");
        tx.copy_formats_then_erased(offer, |s, res, _| {
            s.downcast::<App>().copy_results.push(res);
        });
    });
    rt.frame(0.0);
    assert_eq!(rt.state.copy_results.len(), 3);
    assert!(rt.state.copy_results[2].is_ok());

    rt.update(|_, tx| queue_clipboard_reads_erased(tx, "application/x-rune-test"));
    rt.frame(0.0);
    assert_eq!(rt.state.read_text.as_deref(), Some("offer text"));
    assert!(rt.state.formats.iter().any(|f| f == "application/x-rune-test"));
    assert_eq!(rt.state.format_bytes.as_ref().and_then(|o| o.as_deref()), Some(&b"xyz"[..]));
    assert!(rt.state.primary_text.is_some());
    assert!(rt.state.primary_bytes.is_some());

    // copy_image_then_erased (both valid RGBA image and failed decode)
    let images = ImageCache::new(Arc::new(|| {}));
    let good = images.rgba(2, 1, vec![255, 0, 0, 255, 0, 255, 0, 255]);
    good.wait().unwrap();
    rt.update(|_, tx| {
        tx.copy_image_then_erased(&good, |s, res, _| {
            s.downcast::<App>().copy_image_results.push(res);
        });
    });
    rt.frame(0.0);
    let bad = images.load(b"not-a-valid-image".as_slice());
    assert!(bad.wait().is_err());
    rt.update(|_, tx| {
        tx.copy_image_then_erased(&bad, |s, res, _| {
            s.downcast::<App>().copy_image_results.push(res);
        });
    });
    rt.frame(0.0);
    assert_eq!(rt.state.copy_image_results.len(), 2);
    assert_eq!(rt.state.copy_image_results[0], Ok(()));
    assert!(matches!(rt.state.copy_image_results[1], Err(CopyImageError::DecodeFailed(_))));
}

#[test]
fn runtime_tx_pick_text_hit_and_highlights_erased() {
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .size(240.0, 200.0)
            .child(
                col()
                    .key("board")
                    .size(120.0, 60.0)
                    .child(el().key("slot").size(100.0, 50.0))
                    .child(
                        el().key("card")
                            .pin(Some(0.0), Some(0.0), None, None)
                            .size(100.0, 50.0),
                    ),
            )
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .size(200.0, 50.0)
                    .on_edit(|s: &mut App| &mut s.edit),
            )
            .child(
                col()
                    .key("vp")
                    .size(160.0, 60.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        text("row 0 match")
                            .font(TextStyle::new(14.0, 400.0).lh(20.0))
                            .h(20.0)
                            .text_highlight(TextHighlight::new(6..11, Color::WHITE).key("m-0")),
                    ),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (240.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (fx, fy) = rt.find("field").unwrap();

    rt.update(|_, tx| {
        queue_all_picks_erased(
            tx,
            |app, k| app.picked_one.push(k),
            |app, stack| app.picked_stacks.push(stack),
        );
        queue_text_queries_erased(tx, fx, fy, 0);
        tx.read_highlights_after_layout_erased("vp", ["m-0", "missing"], |s, batch, tx| {
            s.downcast::<App>().highlights = Some(batch);
            tx.live_only();
        });
    });
    rt.frame(0.0);

    assert_eq!(
        rt.state.picked_one,
        vec![Some("card".into()), Some("card".into()), Some("card".into()), None]
    );
    assert_eq!(rt.state.picked_stacks.len(), 4);
    assert_eq!(rt.state.picked_stacks[2], ["card", "slot", "board"]);
    assert!(rt.state.picked_stacks[3].is_empty());
    assert!(rt.state.text_offset.flatten().is_some());
    assert!(rt.state.text_line.flatten().is_some());

    let batch = rt.state.highlights.as_ref().expect("highlights batch delivered");
    assert!(batch.highlights[0].is_some());
    assert!(batch.highlights[1].is_none());
}

#[test]
fn runtime_tx_capture_subtree_erased() {
    fn view(_: &App, _: &mut Cx<App>) -> El {
        col().size(120.0, 80.0).child(
            el().key("card")
                .size(40.0, 20.0)
                .fill(Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 }),
        )
    }

    let mut rt = Runtime::new(App::default(), view, (120.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.capture_subtree_erased("card", |s, res, _| {
            s.downcast::<App>().capture_ok = Some(res);
        });
        tx.capture_subtree_erased("nonexistent", |s, res, _| {
            s.downcast::<App>().capture_err = Some(res);
        });
    });
    rt.frame(0.0);
    rt.frame(0.0);

    let pixels = rt.state.capture_ok.as_ref().unwrap().as_ref().expect("card capture ok");
    let (w, h, _) = pixels.to_rgba().expect("captured rgba pixels");
    assert_eq!((w, h), (40, 20));
    assert!(rt.state.capture_err.as_ref().unwrap().is_err());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn runtime_tx_prepare_text_erased_warms_cache_and_shares_latest_slot() {
    fn view(_: &App, _: &mut Cx<App>) -> El { el().size(200.0, 80.0) }
    fn typed_view(_: &App, _: &mut Cx<App>) -> El {
        el().size(200.0, 80.0).child(text("typed warmed line"))
    }

    let mut rt = Runtime::new(App::default(), view, (200.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Typed then erased -> erased wins the single latest slot.
    rt.update(|_, tx| {
        tx.prepare_text(typed_view, None);
        queue_prepare_erased(tx, Some((200.0, 80.0)));
    });
    assert!(rt.text_idle_owed());
    let before = rt.core().text.layout_keys();
    assert!(!rt.text_idle_turn());
    assert!(!rt.text_idle_owed());
    assert!(rt.core().text.layout_keys().len() > before.len(), "erased prepare_text should add shaped layout");

    // Different state type handles StateRef::cast cleanly without panicking.
    let mut other_rt = Runtime::new(OtherState, |_: &OtherState, _: &mut Cx<OtherState>| el(), (100.0, 50.0), Env::new(true, 1.0));
    other_rt.frame(0.0);
    other_rt.update(|_, tx| queue_prepare_erased(tx, None));
    assert!(other_rt.text_idle_owed());
    assert!(!other_rt.text_idle_turn());
}