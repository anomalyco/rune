//! Deterministic unit and headless `Runtime` tests for #4063:
//! - Single-`Rc` opaque handles: `InputPasteHandler`, `InputCopyHandler`, `PillPressHandler`,
//!   `FieldMenuBuildHandler`, `FieldMenuPickHandler`, `PasteHandler`, and `PasteContentHandler`.
//! - Additive zero-allocation `El` setters: `on_input_paste_handler`, `on_input_copy_handler`,
//!   `on_pill_press_handler`, `on_pill_secondary_handler`, `field_menu_handler`,
//!   `on_paste_handler`, and `on_paste_content_handler`.

use std::any::TypeId;
use std::cell::RefCell;
use std::mem::size_of;
use std::rc::Rc;

use crate::clipboard::Forms;
use crate::states::States;
use crate::{
    App, AppSpec, ClipboardContent, Color, Cursor, Cx, EditLens, El, Env, FieldMenuBuildHandler,
    FieldMenuContext, FieldMenuPickHandler, FieldMenuRequest, InputCopyHandler, InputPasteHandler,
    Key, KeyEvent, Mods, PasteContentHandler, PasteHandler, PillPressHandler, PillStyle,
    PointerPress, PopupEntry, PopupItem, PopupMenu, Runtime, StateAccess, TextEdit, TextStyle, Tx,
    col, el, text, text_input,
};

fn sample_menu_ctx() -> FieldMenuContext {
    FieldMenuContext::new(PointerPress { x: 12.0, y: 18.0 }, Some(2), 5, (0, 5), None)
}

fn cmd_key(c: char) -> KeyEvent {
    KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, ..Mods::default() } }
}

fn has_item_id(menu: &PopupMenu, target: &str) -> bool {
    menu.entries().iter().any(|e| matches!(e, PopupEntry::Item(it) if it.id() == target))
}

#[test]
fn field_handles_sizes_reexports_clone_ptr_eq_and_debug() {
    assert_eq!(size_of::<El>(), 160);
    assert!(size_of::<Tx>() <= 400);

    let rc_size = size_of::<Rc<dyn Fn()>>();
    assert_eq!(size_of::<InputPasteHandler>(), rc_size);
    assert_eq!(size_of::<InputCopyHandler>(), rc_size);
    assert_eq!(size_of::<PillPressHandler>(), rc_size);
    assert_eq!(size_of::<FieldMenuBuildHandler>(), rc_size);
    assert_eq!(size_of::<FieldMenuPickHandler>(), rc_size);
    assert_eq!(size_of::<PasteHandler>(), rc_size);
    assert_eq!(size_of::<PasteContentHandler>(), rc_size);

    fn assert_same<A: 'static, B: 'static>() {
        assert_eq!(TypeId::of::<A>(), TypeId::of::<B>());
    }
    assert_same::<crate::el::InputPasteHandler, InputPasteHandler>();
    assert_same::<crate::el::InputCopyHandler, InputCopyHandler>();
    assert_same::<crate::el::PillPressHandler, PillPressHandler>();
    assert_same::<crate::el::FieldMenuBuildHandler, FieldMenuBuildHandler>();
    assert_same::<crate::el::FieldMenuPickHandler, FieldMenuPickHandler>();
    assert_same::<crate::el::PasteHandler, PasteHandler>();
    assert_same::<crate::el::PasteContentHandler, PasteContentHandler>();

    let ip = InputPasteHandler::any(|_, _| false);
    let ic = InputCopyHandler::any(|_, _| None);
    let pp = PillPressHandler::any(|_, _, _| false);
    let fmb = FieldMenuBuildHandler::any(|_, m| m);
    let fmp = FieldMenuPickHandler::any(|_, _, _| {});
    let ph = PasteHandler::any(|_, _| {});
    let pch = PasteContentHandler::any(|_, _| {});

    assert!(ip.ptr_eq(&ip.clone()));
    assert!(!ip.ptr_eq(&InputPasteHandler::any(|_, _| false)));
    assert!(ic.ptr_eq(&ic.clone()));
    assert!(!ic.ptr_eq(&InputCopyHandler::any(|_, _| None)));
    assert!(pp.ptr_eq(&pp.clone()));
    assert!(!pp.ptr_eq(&PillPressHandler::any(|_, _, _| false)));
    assert!(fmb.ptr_eq(&fmb.clone()));
    assert!(!fmb.ptr_eq(&FieldMenuBuildHandler::any(|_, m| m)));
    assert!(fmp.ptr_eq(&fmp.clone()));
    assert!(!fmp.ptr_eq(&FieldMenuPickHandler::any(|_, _, _| {})));
    assert!(ph.ptr_eq(&ph.clone()));
    assert!(!ph.ptr_eq(&PasteHandler::any(|_, _| {})));
    assert!(pch.ptr_eq(&pch.clone()));
    assert!(!pch.ptr_eq(&PasteContentHandler::any(|_, _| {})));

    assert!(format!("{ip:?}").contains("InputPasteHandler"));
    assert!(format!("{ic:?}").contains("InputCopyHandler"));
    assert!(format!("{pp:?}").contains("PillPressHandler"));
    assert!(format!("{fmb:?}").contains("FieldMenuBuildHandler"));
    assert!(format!("{fmp:?}").contains("FieldMenuPickHandler"));
    assert!(format!("{ph:?}").contains("PasteHandler"));
    assert!(format!("{pch:?}").contains("PasteContentHandler"));
}

#[test]
fn field_handles_new_any_from_erased_and_call_including_two_slot_state() {
    #[derive(Default)]
    struct AppA {
        log: Vec<String>,
    }
    #[derive(Default)]
    struct AppB {
        count: usize,
    }

    let any_log: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let mut a = AppA::default();
    let mut b = AppB::default();
    let mut tx = Tx::default();
    let rich = ClipboardContent::new("hello").with_html("<b>hello</b>");
    let press = PointerPress { x: 4.0, y: 8.0 };
    let ctx = sample_menu_ctx();

    // InputPasteHandler
    let ip_new = InputPasteHandler::new(|s: &mut AppA, c, _| {
        s.log.push(format!("ip:new:{}", c.text()));
        true
    });
    let al = any_log.clone();
    let ip_any = InputPasteHandler::any(move |c, _| {
        al.borrow_mut().push(format!("ip:any:{:?}", c.html()));
        false
    });
    let ip_erased = InputPasteHandler::from_erased(|s, c, _| {
        s.downcast::<AppB>().count += c.text().len();
        true
    });
    assert!(ip_new.call(StateAccess::new(States::one(&mut a)), &rich, &mut tx));
    assert!(!ip_any.call(StateAccess::new(States::one(&mut a)), &rich, &mut tx));
    assert!(ip_erased.call(StateAccess::new(States::two(&mut a, &mut b)), &rich, &mut tx));

    // InputCopyHandler
    let ic_new = InputCopyHandler::new(|s: &mut AppA, cut, _| {
        s.log.push(format!("ic:new:{cut}"));
        Some(ClipboardContent::new("custom"))
    });
    let al = any_log.clone();
    let ic_any = InputCopyHandler::any(move |cut, _| {
        al.borrow_mut().push(format!("ic:any:{cut}"));
        None
    });
    let ic_erased = InputCopyHandler::from_erased(|s, cut, _| {
        s.downcast::<AppB>().count += usize::from(cut);
        Some(ClipboardContent::new("erased"))
    });
    assert_eq!(
        ic_new.call(StateAccess::new(States::one(&mut a)), false, &mut tx).unwrap().text(),
        "custom"
    );
    assert!(ic_any.call(StateAccess::new(States::one(&mut a)), true, &mut tx).is_none());
    assert_eq!(
        ic_erased.call(StateAccess::new(States::two(&mut a, &mut b)), true, &mut tx).unwrap().text(),
        "erased"
    );

    // PillPressHandler
    let pp_new = PillPressHandler::new(|s: &mut AppA, id, p, _| {
        s.log.push(format!("pp:new:{id}:{:.0}", p.x));
        true
    });
    let al = any_log.clone();
    let pp_any = PillPressHandler::any(move |id, p, _| {
        al.borrow_mut().push(format!("pp:any:{id}:{:.0}", p.y));
        false
    });
    let pp_erased = PillPressHandler::from_erased(|s, id, _, _| {
        s.downcast::<AppB>().count += id.len();
        true
    });
    assert!(pp_new.call(StateAccess::new(States::one(&mut a)), "u:1", press, &mut tx));
    assert!(!pp_any.call(StateAccess::new(States::one(&mut a)), "u:2", press, &mut tx));
    assert!(pp_erased.call(StateAccess::new(States::two(&mut a, &mut b)), "u:3", press, &mut tx));

    // FieldMenuBuildHandler
    let fmb_new = FieldMenuBuildHandler::new(|s: &mut AppA, c, m| {
        s.log.push(format!("fmb:new:{:?}", c.hit_offset()));
        m.item(PopupItem::new("a", "A"))
    });
    let al = any_log.clone();
    let fmb_any = FieldMenuBuildHandler::any(move |c, m| {
        al.borrow_mut().push(format!("fmb:any:{:.0}", c.point().x));
        m.item(PopupItem::new("b", "B"))
    });
    let fmb_erased = FieldMenuBuildHandler::from_erased(|s, _, m| {
        s.downcast::<AppB>().count += 1;
        m.item(PopupItem::new("c", "C"))
    });
    let m1 = fmb_new.call(StateAccess::new(States::one(&mut a)), &ctx, PopupMenu::new());
    let m2 = fmb_any.call(StateAccess::new(States::one(&mut a)), &ctx, m1);
    let m3 = fmb_erased.call(StateAccess::new(States::two(&mut a, &mut b)), &ctx, m2);
    assert!(has_item_id(&m3, "a") && has_item_id(&m3, "b") && has_item_id(&m3, "c"));

    // FieldMenuPickHandler
    let fmp_new = FieldMenuPickHandler::new(|s: &mut AppA, id, c, _| {
        s.log.push(format!("fmp:new:{id}:{:.0}", c.point().y));
    });
    let al = any_log.clone();
    let fmp_any = FieldMenuPickHandler::any(move |id, _, _| {
        al.borrow_mut().push(format!("fmp:any:{id}"));
    });
    let fmp_erased = FieldMenuPickHandler::from_erased(|s, id, _, _| {
        s.downcast::<AppB>().count += id.len();
    });
    fmp_new.call(StateAccess::new(States::one(&mut a)), "fmt", &ctx, &mut tx);
    fmp_any.call(StateAccess::new(States::one(&mut a)), "lint", &ctx, &mut tx);
    fmp_erased.call(StateAccess::new(States::two(&mut a, &mut b)), "go", &ctx, &mut tx);

    // PasteHandler (including empty string: ClipboardContent::new("") has_plain() == true)
    let ph_new = PasteHandler::new(|s: &mut AppA, t, _| {
        s.log.push(format!("ph:new:{t}"));
    });
    let al = any_log.clone();
    let ph_any = PasteHandler::any(move |t, _| {
        al.borrow_mut().push(format!("ph:any:len={}", t.len()));
    });
    let ph_erased = PasteHandler::from_erased(|s, t, _| {
        s.downcast::<AppB>().count += t.len();
    });
    ph_new.call(StateAccess::new(States::one(&mut a)), "plain", &mut tx);
    ph_any.call(StateAccess::new(States::one(&mut a)), "", &mut tx);
    ph_erased.call(StateAccess::new(States::two(&mut a, &mut b)), "xy", &mut tx);

    // PasteContentHandler
    let pch_new = PasteContentHandler::new(|s: &mut AppA, c, _| {
        s.log.push(format!("pch:new:{}:{:?}", c.text(), c.html()));
    });
    let al = any_log.clone();
    let pch_any = PasteContentHandler::any(move |c, _| {
        al.borrow_mut().push(format!("pch:any:{}", c.is_rich()));
    });
    let pch_erased = PasteContentHandler::from_erased(|s, c, _| {
        s.downcast::<AppB>().count += c.text().len();
    });
    pch_new.call(StateAccess::new(States::one(&mut a)), &rich, &mut tx);
    pch_any.call(StateAccess::new(States::one(&mut a)), &rich, &mut tx);
    pch_erased.call(StateAccess::new(States::two(&mut a, &mut b)), &rich, &mut tx);

    assert_eq!(
        a.log,
        [
            "ip:new:hello",
            "ic:new:false",
            "pp:new:u:1:4",
            "fmb:new:Some(2)",
            "fmp:new:fmt:18",
            "ph:new:plain",
            "pch:new:hello:Some(\"<b>hello</b>\")",
        ]
    );
    assert_eq!(
        *any_log.borrow(),
        [
            "ip:any:Some(\"<b>hello</b>\")",
            "ic:any:true",
            "pp:any:u:2:8",
            "fmb:any:12",
            "fmp:any:lint",
            "ph:any:len=0",
            "pch:any:true",
        ]
    );
    // 5 ("hello") + 1 (true) + 3 ("u:3") + 1 (fmb) + 2 ("go") + 2 ("xy") + 5 ("hello") = 19
    assert_eq!(b.count, 19);
}

#[test]
#[should_panic]
fn input_paste_handler_wrong_state_panics() {
    struct Wanted;
    struct Wrong;
    let h = InputPasteHandler::new(|_: &mut Wanted, _, _| true);
    let mut wrong = Wrong;
    let mut tx = Tx::default();
    h.call(StateAccess::new(States::one(&mut wrong)), &ClipboardContent::new("x"), &mut tx);
}

#[test]
fn setters_move_rc_without_extra_allocation_and_noop_on_non_input() {
    let ip = InputPasteHandler::any(|_, _| false);
    let ic = InputCopyHandler::any(|_, _| None);
    let pp = PillPressHandler::any(|_, _, _| false);
    let ps = PillPressHandler::any(|_, _, _| true);
    let fmb = FieldMenuBuildHandler::any(|_, m| m);
    let fmp = FieldMenuPickHandler::any(|_, _, _| {});
    let ph = PasteHandler::any(|_, _| {});
    let pch = PasteContentHandler::any(|_, _| {});

    let edit = TextEdit::default();
    let field = text_input(&edit, TextStyle::new(14.0, 400.0))
        .on_input_paste_handler(ip.clone())
        .on_input_copy_handler(ic.clone())
        .on_pill_press_handler(pp.clone())
        .on_pill_secondary_handler(ps.clone())
        .field_menu_handler(fmb.clone(), fmp.clone());

    let inp = field.cold.input.as_deref().expect("text_input carries InputSpec");
    assert!(Rc::ptr_eq(inp.paste.as_ref().unwrap(), &ip.0));
    assert!(Rc::ptr_eq(inp.copy.as_ref().unwrap(), &ic.0));
    assert!(Rc::ptr_eq(inp.on_pill_press.as_ref().unwrap(), &pp.0));
    assert!(Rc::ptr_eq(inp.on_pill_secondary.as_ref().unwrap(), &ps.0));
    let (build_rc, pick_rc) = inp.field_menu.as_ref().unwrap();
    assert!(Rc::ptr_eq(build_rc, &fmb.0));
    assert!(Rc::ptr_eq(pick_rc, &fmp.0));

    // Silent no-op on non-input elements (and does not allocate `cold` on plain `el()`).
    let plain = el()
        .on_input_paste_handler(ip.clone())
        .on_input_copy_handler(ic.clone())
        .on_pill_press_handler(pp.clone())
        .on_pill_secondary_handler(ps.clone())
        .field_menu_handler(fmb.clone(), fmp.clone());
    assert!(plain.cold.get().is_none());

    let txt = text("static")
        .on_input_paste_handler(ip)
        .on_input_copy_handler(ic)
        .on_pill_press_handler(pp)
        .on_pill_secondary_handler(ps)
        .field_menu_handler(fmb, fmp);
    assert!(txt.cold.get().and_then(|c| c.input.as_ref()).is_none());

    // Root paste setters move Rc directly, set `rich`, and overwrite each other.
    let root_plain = el().on_paste_handler(ph.clone());
    let p_plain = root_plain.handlers.get().unwrap().on_paste.as_ref().unwrap();
    assert!(!p_plain.rich);
    assert!(Rc::ptr_eq(&p_plain.call, &ph.0));

    let root_rich = root_plain.on_paste_content_handler(pch.clone());
    let p_rich = root_rich.handlers.get().unwrap().on_paste.as_ref().unwrap();
    assert!(p_rich.rich);
    assert!(Rc::ptr_eq(&p_rich.call, &pch.0));

    let root_plain_again = root_rich.on_paste_handler(ph.clone());
    let p_again = root_plain_again.handlers.get().unwrap().on_paste.as_ref().unwrap();
    assert!(!p_again.rich);
    assert!(Rc::ptr_eq(&p_again.call, &ph.0));
}

#[test]
fn runtime_input_paste_copy_and_root_paste_handlers_match_generic_contract() {
    #[derive(Default)]
    struct App {
        edit: TextEdit,
        secret: TextEdit,
        take_paste: bool,
        custom_copy: bool,
        field_pastes: Vec<Option<String>>,
        copies: Vec<bool>,
        root_rich: Vec<(String, Option<String>)>,
    }

    let mut init = App::default();
    init.edit = TextEdit::new("hello world");
    init.edit.set_selection(0, 5);
    init.secret = TextEdit::new("s3cr3t");
    init.secret.set_selection(0, 6);

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let st = TextStyle::new(14.0, 400.0);
        col()
            .size(260.0, 140.0)
            .on_paste_content_handler(PasteContentHandler::new(|s: &mut App, c, _| {
                s.root_rich.push((c.text().to_owned(), c.html().map(str::to_owned)));
            }))
            .child(
                text_input(&s.edit, st)
                    .key("edit")
                    .size(240.0, 36.0)
                    .on_edit_handler(EditLens::new(|s: &mut App| &mut s.edit))
                    .on_input_paste_handler(InputPasteHandler::new(|s: &mut App, c, _| {
                        s.field_pastes.push(c.html().map(str::to_owned));
                        if s.take_paste {
                            s.edit.paste("[taken]");
                        }
                        s.take_paste
                    }))
                    .on_input_copy_handler(InputCopyHandler::new(|s: &mut App, cut, _| {
                        s.copies.push(cut);
                        s.custom_copy.then(|| {
                            ClipboardContent::new(format!("UP:{}", s.edit.selected().to_uppercase()))
                        })
                    })),
            )
            .child(
                text_input(&s.secret, st)
                    .key("secret")
                    .secure()
                    .size(240.0, 36.0)
                    .on_edit_handler(EditLens::new(|s: &mut App| &mut s.secret))
                    .on_input_copy_handler(InputCopyHandler::new(|s: &mut App, cut, _| {
                        s.copies.push(cut);
                        Some(ClipboardContent::new("LEAK"))
                    })),
            )
    }

    let board = crate::clipboard::memory();
    let mut rt = Runtime::new(init, view, (260.0, 140.0), Env::new(true, 1.0));
    rt.use_clipboard(&board);
    rt.frame(0.0);

    // Unfocused root `on_paste_content_handler` requests all forms and receives sanitized HTML.
    assert_eq!(rt.paste_forms(None), Forms::All);
    board.set_content(ClipboardContent::new("Hi").with_html("<b>Hi</b><script>x()</script>"));
    rt.update(|_, tx| tx.request_paste());
    rt.frame(0.0);
    assert_eq!(rt.state.root_rich, [("Hi".to_owned(), Some("<b>Hi</b>".to_owned()))]);

    // Focused field Copy with custom `Some(...)`, then Cut with `None` fallback.
    rt.update(|s, _| {
        s.edit.focused = true;
        s.custom_copy = true;
    });
    rt.frame(0.0);
    rt.key(cmd_key('c'));
    rt.frame(0.0);
    assert_eq!(rt.state.copies, [false]);
    assert_eq!(board.content().unwrap().text(), "UP:HELLO");
    assert_eq!(rt.state.edit.text, "hello world");

    rt.update(|s, _| s.custom_copy = false);
    rt.frame(0.0);
    rt.key(cmd_key('x'));
    rt.frame(0.0);
    assert_eq!(rt.state.copies, [false, true]);
    assert_eq!(board.content().unwrap().text(), "hello");
    assert_eq!(rt.state.edit.text, " world");

    // Empty selection does not invoke `on_input_copy_handler`.
    rt.key(cmd_key('c'));
    rt.frame(0.0);
    assert_eq!(rt.state.copies, [false, true]);

    // Secure field never invokes `on_input_copy_handler`.
    rt.update(|s, _| {
        s.edit.focused = false;
        s.secret.focused = true;
    });
    rt.frame(0.0);
    rt.key(cmd_key('c'));
    rt.frame(0.0);
    assert_eq!(rt.state.copies, [false, true]);

    // Focused field `on_input_paste_handler`: false declines to default paste, true consumes.
    rt.update(|s, _| {
        s.secret.focused = false;
        s.edit.focused = true;
        s.take_paste = false;
    });
    rt.frame(0.0);
    assert_eq!(rt.paste_forms(rt.paste_target().as_deref()), Forms::All);
    board.set_content(ClipboardContent::new("hey").with_html("<i>hey</i>"));
    rt.update(|_, tx| tx.request_paste());
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "hey world");

    rt.update(|s, _| s.take_paste = true);
    rt.frame(0.0);
    rt.update(|_, tx| tx.request_paste());
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "hey[taken] world");
    assert_eq!(rt.state.field_pastes, [Some("<i>hey</i>".to_owned()), Some("<i>hey</i>".to_owned())]);

    // Plain root `on_paste_handler` uses `Forms::Text`, skips HTML-only clipboard, and handles text.
    let mut plain_rt = Runtime::new(
        Vec::<String>::new(),
        |_: &Vec<String>, _: &mut Cx<Vec<String>>| {
            col()
                .size(120.0, 80.0)
                .on_paste_handler(PasteHandler::new(|s: &mut Vec<String>, t, _| {
                    s.push(t.to_owned());
                }))
        },
        (120.0, 80.0),
        Env::new(true, 1.0),
    );
    plain_rt.use_clipboard(&board);
    plain_rt.frame(0.0);
    assert_eq!(plain_rt.paste_forms(None), Forms::Text);
    board.set_content(ClipboardContent::new("").with_html("<b>only-html</b>"));
    plain_rt.update(|_, tx| tx.request_paste());
    plain_rt.frame(0.0);
    assert!(plain_rt.state.is_empty(), "HTML-only clipboard must not fire PasteHandler");

    board.set_content(ClipboardContent::new("plain-text"));
    plain_rt.update(|_, tx| tx.request_paste());
    plain_rt.frame(0.0);
    assert_eq!(plain_rt.state, ["plain-text"]);
}

#[test]
fn runtime_pill_press_secondary_and_field_menu_handlers_across_two_state_types() {
    const BG: Color = Color { r: 0.2, g: 0.5, b: 0.9, a: 0.35 };
    const STYLE: TextStyle = TextStyle::new(14.0, 400.0).lh(20.0);

    fn non_generic_field(
        edit: &TextEdit,
        lens: EditLens,
        pill_press: PillPressHandler,
        pill_secondary: PillPressHandler,
        menu_build: FieldMenuBuildHandler,
        menu_pick: FieldMenuPickHandler,
    ) -> El {
        col().size(320.0, 120.0).padding(8.0).child(
            text_input(edit, STYLE)
                .key("field")
                .size(280.0, 44.0)
                .pill_style(|_| PillStyle::new().bg(BG))
                .on_edit_handler(lens)
                .on_pill_press_handler(pill_press)
                .on_pill_secondary_handler(pill_secondary)
                .field_menu_handler(menu_build, menu_pick),
        )
    }

    struct StateA {
        edit: TextEdit,
        events: Vec<String>,
        requests: Vec<FieldMenuRequest>,
        suppress_menu: bool,
    }
    struct StateB {
        edit: TextEdit,
        events: Vec<String>,
        requests: Vec<FieldMenuRequest>,
    }

    fn make_edit() -> TextEdit {
        let mut e = TextEdit::new("").rich();
        e.insert_pill("user:ada", "@ada");
        e.insert(" hello world");
        e
    }

    let app_a = App::new(AppSpec::new(
        "erased-field-a",
        (320.0, 120.0),
        || StateA {
            edit: make_edit(),
            events: Vec::new(),
            requests: Vec::new(),
            suppress_menu: false,
        },
        |s: &StateA, _| {
            non_generic_field(
                &s.edit,
                EditLens::new(|s: &mut StateA| &mut s.edit),
                PillPressHandler::new(|s: &mut StateA, id, _, _| {
                    s.events.push(format!("a:press:{id}"));
                    true
                }),
                PillPressHandler::new(|s: &mut StateA, id, _, _| {
                    s.events.push(format!("a:sec:{id}"));
                    true
                }),
                FieldMenuBuildHandler::new(|s: &mut StateA, _, menu| {
                    if s.suppress_menu {
                        PopupMenu::new()
                    } else {
                        menu.item(PopupItem::new("format-a", "Format A"))
                    }
                }),
                FieldMenuPickHandler::new(|s: &mut StateA, id, _, _| {
                    s.events.push(format!("a:pick:{id}"));
                }),
            )
        },
    ))
    .in_window_popup_menus(true)
    .on_field_menu(|s: &mut StateA, req, _| s.requests.push(req));

    let mut rt_a = app_a.headless_runtime((320.0, 120.0), Env::new(true, 1.0));
    rt_a.frame(0.0);

    let chip = rt_a
        .instances
        .iter()
        .find(|q| q.kind() == Some(crate::render::Kind::Rect) && q.fill[3] > 0.2)
        .expect("pill chip rect")
        .rect;
    let (px, py) = (chip[0] + chip[2] * 0.5, chip[1] + chip[3] * 0.5);
    rt_a.pointer_move(px, py);
    rt_a.frame(0.0);
    assert_eq!(rt_a.cursor(), Cursor::Pointer);

    rt_a.pointer_down(px, py);
    rt_a.pointer_up(px, py);
    rt_a.frame(0.0);

    rt_a.secondary_down(px, py);
    rt_a.secondary_up(px, py);
    rt_a.frame(0.0);
    assert!(rt_a.state.requests.is_empty(), "consumed pill_secondary suppresses field menu");

    // Right-click in plain text to the right of the pill to open `field_menu_handler`.
    let (mx, my) = (chip[0] + chip[2] + 40.0, py);
    rt_a.secondary_down(mx, my);
    rt_a.secondary_up(mx, my);
    rt_a.frame(0.0);
    assert_eq!(rt_a.state.requests.len(), 1);
    assert!(has_item_id(rt_a.state.requests[0].menu(), "format-a"));

    rt_a.update(|_, tx| tx.resolve_field_menu(Some("format-a")));
    rt_a.frame(0.0);
    assert_eq!(rt_a.state.events, ["a:press:user:ada", "a:sec:user:ada", "a:pick:format-a"]);

    // Returning an empty menu suppresses the popup request.
    rt_a.update(|s, _| {
        s.requests.clear();
        s.suppress_menu = true;
    });
    rt_a.frame(0.0);
    rt_a.secondary_down(mx, my);
    rt_a.secondary_up(mx, my);
    rt_a.frame(0.0);
    assert!(rt_a.state.requests.is_empty());

    // Reuse the exact same non-generic builder with a completely different state type `StateB`.
    let app_b = App::new(AppSpec::new(
        "erased-field-b",
        (320.0, 120.0),
        || StateB { edit: make_edit(), events: Vec::new(), requests: Vec::new() },
        |s: &StateB, _| {
            non_generic_field(
                &s.edit,
                EditLens::from_erased(|sa| &mut sa.downcast::<StateB>().edit),
                PillPressHandler::from_erased(|sa, id, _, _| {
                    sa.downcast::<StateB>().events.push(format!("b:press:{id}"));
                    true
                }),
                PillPressHandler::from_erased(|sa, id, _, _| {
                    sa.downcast::<StateB>().events.push(format!("b:sec:{id}"));
                    false
                }),
                FieldMenuBuildHandler::from_erased(|_, _, menu| {
                    menu.item(PopupItem::new("format-b", "Format B"))
                }),
                FieldMenuPickHandler::from_erased(|sa, id, _, _| {
                    sa.downcast::<StateB>().events.push(format!("b:pick:{id}"));
                }),
            )
        },
    ))
    .in_window_popup_menus(true)
    .on_field_menu(|s: &mut StateB, req, _| s.requests.push(req));

    let mut rt_b = app_b.headless_runtime((320.0, 120.0), Env::new(true, 1.0));
    rt_b.frame(0.0);
    let chip_b = rt_b
        .instances
        .iter()
        .find(|q| q.kind() == Some(crate::render::Kind::Rect) && q.fill[3] > 0.2)
        .expect("pill chip rect")
        .rect;
    let (bx, by) = (chip_b[0] + chip_b[2] * 0.5, chip_b[1] + chip_b[3] * 0.5);
    rt_b.pointer_down(bx, by);
    rt_b.pointer_up(bx, by);
    rt_b.frame(0.0);
    // `pill_secondary` returns `false`, so it falls through to `field_menu_handler`.
    rt_b.secondary_down(bx, by);
    rt_b.secondary_up(bx, by);
    rt_b.frame(0.0);
    assert_eq!(rt_b.state.requests.len(), 1);
    assert!(has_item_id(rt_b.state.requests[0].menu(), "format-b"));
    rt_b.update(|_, tx| tx.resolve_field_menu(Some("format-b")));
    rt_b.frame(0.0);
    assert_eq!(rt_b.state.events, ["b:press:user:ada", "b:sec:user:ada", "b:pick:format-b"]);
}
