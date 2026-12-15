//! Unit and headless integration tests for type-erased native menus (`MenuActionHandler`,
//! `ErasedMenu`, `ErasedMenuItem`, `ErasedMenuItemAction`, `MenuItem::with_handler`,
//! `MenuItem::about_with_handler`, `MenuItem::from_erased`, `MenuItem::erased_action`,
//! `MenuItem::invoke_erased`, `MenuItemAction::{call_erased, try_call_erased, to_tx_handler}`,
//! `App::menu_item_erased`, `AppHandle::set_menu_erased`, and erased Edit menu builders).

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::states::States;
use crate::{AppSpec, Env, Runtime, StateAccess, TextSubstitutions, Tx, TxHandler, el};

fn drain<S: 'static>(app: &App<S>, s: &mut S) {
    for update in app.shared.take().updates {
        update(s, &mut Tx::default());
    }
}

#[test]
fn erased_menu_types_are_send_sync_clone_and_debug() {
    fn assert_send_sync_clone<T: Send + Sync + Clone>() {}
    fn assert_debug<T: std::fmt::Debug>() {}

    assert_send_sync_clone::<MenuActionHandler>();
    assert_send_sync_clone::<ErasedMenuItem>();
    assert_send_sync_clone::<ErasedMenuItemAction>();
    assert_send_sync_clone::<MenuItem<Rc<()>>>();
    assert_send_sync_clone::<MenuItemAction<Rc<()>>>();
    assert_debug::<MenuActionHandler>();
    assert_debug::<ErasedMenu>();
    assert_debug::<ErasedMenuItemAction>();

    let h = MenuActionHandler::any(|_| {});
    assert_eq!(format!("{h:?}"), "MenuActionHandler { .. }");
    let item = ErasedMenuItem::with_handler("Run", h.clone());
    let action = item.action().unwrap();
    assert_eq!(format!("{action:?}"), "MenuItemAction { .. }");
}

#[test]
fn menu_action_handler_constructors_invocation_ptr_eq_and_tx_handler_conversion() {
    struct StateA {
        hits: usize,
        b1: Option<TxHandler>,
        b2: Option<TxHandler>,
    }
    struct StateB {
        other: usize,
    }

    let typed = MenuActionHandler::new(|s: &mut StateA, _| s.hits += 1);
    let typed_clone = typed.clone();
    let other_typed = MenuActionHandler::new(|s: &mut StateA, _| s.hits += 1);
    assert!(typed.ptr_eq(&typed_clone));
    assert!(!typed.ptr_eq(&other_typed));

    let mut a = StateA { hits: 0, b1: None, b2: None };
    let mut b = StateB { other: 0 };
    let mut tx = Tx::default();

    typed.call_typed(&mut a, &mut tx);
    typed.call(StateAccess::new(States::one(&mut a)), &mut tx);
    assert_eq!(a.hits, 2);

    // `new` panics on a state mismatch.
    let mismatch = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        typed.call_typed(&mut b, &mut Tx::default());
    }));
    assert!(mismatch.is_err(), "MenuActionHandler::new must panic on state mismatch");

    // `try_new` silently skips on a state mismatch.
    let checked = MenuActionHandler::try_new(|s: &mut StateA, _| s.hits += 10);
    checked.call_typed(&mut b, &mut tx);
    assert_eq!(a.hits, 2);
    assert_eq!(b.other, 0);
    checked.call_typed(&mut a, &mut tx);
    assert_eq!(a.hits, 12);

    // `any` runs against any state type.
    let any_hits = Arc::new(AtomicUsize::new(0));
    let any_hits_cb = Arc::clone(&any_hits);
    let any_handler = MenuActionHandler::any(move |_| {
        any_hits_cb.fetch_add(1, Ordering::Relaxed);
    });
    any_handler.call_typed(&mut a, &mut tx);
    any_handler.call_typed(&mut b, &mut tx);
    assert_eq!(any_hits.load(Ordering::Relaxed), 2);

    // `from_erased` receives full `StateAccess`.
    let erased = MenuActionHandler::from_erased(|mut s, _| {
        if let Some(a) = s.reborrow().cast::<StateA>() {
            a.hits += 100;
        } else if let Some(b) = s.cast::<StateB>() {
            b.other += 5;
        }
    });
    erased.call_typed(&mut a, &mut tx);
    erased.call_typed(&mut b, &mut tx);
    assert_eq!(a.hits, 112);
    assert_eq!(b.other, 5);

    // `to_tx_handler` and `From<MenuActionHandler> for TxHandler` wire cleanly into `El::on_press`.
    let from_ref: TxHandler = typed.to_tx_handler();
    let from_into: TxHandler = checked.into();
    let mut rt = Runtime::new(
        StateA { hits: 0, b1: Some(from_ref), b2: Some(from_into) },
        |s: &StateA, _| {
            crate::col()
                .size(200.0, 80.0)
                .child(el().key("b1").size(80.0, 30.0).on_press(s.b1.clone().unwrap()))
                .child(el().key("b2").size(80.0, 30.0).on_press(s.b2.clone().unwrap()))
        },
        (200.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (x1, y1) = rt.find("b1").unwrap();
    rt.pointer_down(x1, y1);
    rt.pointer_up(x1, y1);
    rt.frame(0.0);
    assert_eq!(rt.state.hits, 1);

    let (x2, y2) = rt.find("b2").unwrap();
    rt.pointer_down(x2, y2);
    rt.pointer_up(x2, y2);
    rt.frame(0.0);
    assert_eq!(rt.state.hits, 11);
}

#[test]
fn menu_item_action_erased_dispatch_skips_erased_menu_downcast_and_converts_to_tx_handler() {
    #[derive(Default)]
    struct AppState {
        log: Vec<&'static str>,
    }
    struct OtherState;

    let erased_handler = MenuActionHandler::new(|s: &mut AppState, _| s.log.push("erased"));
    let erased_item = ErasedMenuItem::with_handler("Erased", erased_handler.clone());
    assert!(erased_item.erased_action().unwrap().ptr_eq(&erased_handler));
    assert!(ErasedMenuItem::separator().erased_action().is_none());
    assert!(ErasedMenuItem::submenu("Sub", []).erased_action().is_none());

    let erased_action: ErasedMenuItemAction = erased_item.action().unwrap();
    let mut app = AppState::default();
    let mut other = OtherState;
    let mut tx = Tx::default();

    // `ErasedMenuItemAction::call_erased` and `try_call_erased` must invoke `h.call(state, tx)`
    // directly without attempting to downcast to `ErasedMenu`.
    erased_action.call_erased(StateAccess::new(States::one(&mut app)), &mut tx);
    assert!(erased_action.try_call_erased(StateAccess::new(States::one(&mut app)), &mut tx));
    assert_eq!(app.log, ["erased", "erased"]);

    // `invoke_erased` honors enabled/disabled, separator, and submenu rules.
    assert!(erased_item.invoke_erased(StateAccess::new(States::one(&mut app)), &mut tx));
    let disabled = ErasedMenuItem::with_handler("Off", erased_handler.clone()).enabled(false);
    assert!(!disabled.invoke_erased(StateAccess::new(States::one(&mut app)), &mut tx));
    assert!(!ErasedMenuItem::separator().invoke_erased(StateAccess::new(States::one(&mut app)), &mut tx));
    assert!(
        !ErasedMenuItem::submenu("Sub", [erased_item.clone()])
            .invoke_erased(StateAccess::new(States::one(&mut app)), &mut tx)
    );
    assert_eq!(app.log, ["erased", "erased", "erased"]);

    // Typed `MenuItemAction<AppState>` checks `AppState` in `try_call_erased` and wraps in `erased_action`.
    let typed_fn = MenuItem::<AppState>::new("Fn", |s, _| s.log.push("fn"));
    let typed_shared = MenuItem::<AppState>::with_action("Shared", |s, _| s.log.push("shared"));
    let fn_act = typed_fn.action().unwrap();
    let shared_act = typed_shared.action().unwrap();
    assert!(!fn_act.try_call_erased(StateAccess::new(States::one(&mut other)), &mut tx));
    assert!(!shared_act.try_call_erased(StateAccess::new(States::one(&mut other)), &mut tx));
    assert!(fn_act.try_call_erased(StateAccess::new(States::one(&mut app)), &mut tx));
    assert!(shared_act.try_call_erased(StateAccess::new(States::one(&mut app)), &mut tx));
    typed_fn.erased_action().unwrap().call_typed(&mut app, &mut tx);
    typed_shared.erased_action().unwrap().call_typed(&mut app, &mut tx);

    let tx_from_erased: TxHandler = erased_action.to_tx_handler();
    let tx_from_into: TxHandler = erased_action.into();
    let tx_from_fn: TxHandler = fn_act.into();
    tx_from_erased.call(StateAccess::new(States::one(&mut app)), &mut tx);
    tx_from_into.call(StateAccess::new(States::one(&mut app)), &mut tx);
    tx_from_fn.call(StateAccess::new(States::one(&mut app)), &mut tx);
    assert_eq!(
        app.log,
        ["erased", "erased", "erased", "fn", "shared", "fn", "shared", "erased", "erased", "fn"]
    );
}

#[test]
fn app_menu_item_erased_set_menu_erased_into_typed_and_edit_action_builders() {
    #[derive(Default)]
    struct Editor {
        log: Vec<&'static str>,
        subs: TextSubstitutions,
        spellcheck: bool,
    }

    let leaf_handler = MenuActionHandler::new(|s: &mut Editor, _| s.log.push("nested"));
    let nested = ErasedMenuItem::submenu(
        "Export",
        [
            ErasedMenuItem::with_handler("PDF", leaf_handler.clone()).id("export.pdf"),
            ErasedMenuItem::separator(),
        ],
    )
    .id("file.export")
    .menu("File");

    // `into_typed` preserves `MenuActionHandler` in O(1) across nested submenus.
    let typed_nested: MenuItem<Editor> = MenuItem::from_erased(nested.clone());
    let typed_leaf_handler = typed_nested.children().unwrap()[0].erased_action().unwrap();
    assert!(typed_leaf_handler.ptr_eq(&leaf_handler));

    let about = ErasedMenuItem::about_with_handler(
        "About Demo",
        MenuActionHandler::new(|s: &mut Editor, _| s.log.push("about")),
    )
    .id("app.about");
    assert!(about.is_about());

    let app = App::new(AppSpec::new("erased-menu", (120.0, 120.0), Editor::default, |_, _| el()))
        .menu_item_erased(about)
        .menu_item_erased(nested);
    let _guard = MenuGuard::attach(&app.shared, true);
    let mut state = Editor::default();

    fire(&app.shared, "app.about").unwrap();
    fire(&app.shared, "export.pdf").unwrap();
    drain(&app, &mut state);
    assert_eq!(state.log, ["about", "nested"]);

    // Replace menu via `AppHandle::set_menu_erased` using erased standard Edit action builders.
    let subs_sub = ErasedMenuItem::substitutions_submenu_erased(
        state.subs,
        |s: StateAccess<'_>, action: StandardEditAction, _| {
            let ed = s.downcast::<Editor>();
            action.toggle_substitutions(&mut ed.subs);
        },
    );
    let spell_sub = ErasedMenuItem::spelling_submenu_with_handler(
        state.spellcheck,
        MenuActionHandler::new(|s: &mut Editor, _| s.spellcheck = !s.spellcheck),
    );
    app.handle().set_menu_erased([subs_sub, spell_sub]).unwrap();

    fire(&app.shared, StandardEditAction::SmartQuotes.id()).unwrap();
    fire(&app.shared, StandardEditAction::SmartDashes.id()).unwrap();
    fire(&app.shared, StandardEditAction::CheckSpellingWhileTyping.id()).unwrap();
    drain(&app, &mut state);
    assert!(state.subs.smart_quotes);
    assert!(state.subs.smart_dashes);
    assert!(!state.subs.text_replacement);
    assert!(state.spellcheck);
}

#[test]
fn erased_menu_item_new_and_with_action_run_without_downcast_panic_and_borrowed_state_invoke_compiles() {
    #[derive(Default)]
    struct RealApp {
        ignored: usize,
    }

    // 1. Inherited `ErasedMenuItem::new` / `with_action` must execute cleanly without panicking on
    // `ErasedMenu` downcast, both via `into_typed::<RealApp>()` and direct `call_erased` / `try_call_erased`.
    let quit_item = ErasedMenuItem::new("Quit", |_, tx| tx.quit());
    let shared_hits = Arc::new(AtomicUsize::new(0));
    let shared_hits_cb = Arc::clone(&shared_hits);
    let shared_item = ErasedMenuItem::with_action("Ping", move |_, _| {
        shared_hits_cb.fetch_add(1, Ordering::Relaxed);
    });

    let mut real = RealApp::default();
    let mut tx = Tx::default();
    assert!(quit_item.invoke_erased(StateAccess::new(States::one(&mut real)), &mut tx));
    assert!(shared_item.action().unwrap().try_call_erased(
        StateAccess::new(States::one(&mut real)),
        &mut tx,
    ));
    assert_eq!(shared_hits.load(Ordering::Relaxed), 1);

    let typed_quit: MenuItem<RealApp> = quit_item.into_typed();
    let typed_shared: MenuItem<RealApp> = shared_item.into_typed();
    let mut quit_tx = Tx::default();
    assert!(typed_quit.invoke(&mut real, &mut quit_tx));
    assert!(typed_shared.invoke(&mut real, &mut quit_tx));
    assert_eq!(shared_hits.load(Ordering::Relaxed), 2);
    assert_eq!(real.ignored, 0);

    // 2. Source compatibility: `MenuItem::invoke` and `MenuItemAction::call` remain free of `S: 'static`.
    struct Local {
        count: usize,
    }
    let mut local = Local { count: 0 };
    {
        let borrowed_item =
            MenuItem::<&mut Local>::new("Bump", |s: &mut &mut Local, _| s.count += 1);
        let borrowed_action = borrowed_item.action().unwrap();
        let mut state_ref: &mut Local = &mut local;
        let mut local_tx = Tx::default();
        assert!(borrowed_item.invoke(&mut state_ref, &mut local_tx));
        borrowed_action.call(&mut state_ref, &mut local_tx);
    }
    assert_eq!(local.count, 2);
}