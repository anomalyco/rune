use super::*;
use crate::el;

#[test]
fn menu_item_read_only_accessors_and_invoke_mirror_builder_metadata() {
    #[derive(Default)]
    struct State {
        hits: Vec<&'static str>,
    }

    let save_sc: Shortcut = "mod+s".parse().unwrap();
    let item = MenuItem::new("Save", |s: &mut State, _| s.hits.push("save"))
        .id("file-save")
        .menu("File")
        .after("file-new")
        .key_equivalent(save_sc.clone())
        .access_key('s')
        .menu_access_key('f')
        .keys_first()
        .checked(true)
        .alternate();

    assert_eq!(item.item_id(), "file-save");
    assert_eq!(item.title(), "Save");
    assert_eq!(item.location(), &MenuLocation::Named("File".into()));
    assert_eq!(item.after_anchor(), Some("file-new"));
    assert_eq!(item.key_equivalent_shortcut(), Some(&save_sc));
    assert_eq!(item.access_key_char(), Some('s'));
    assert_eq!(item.menu_access_key_char(), Some('f'));
    assert!(item.is_keys_first());
    assert!(item.is_enabled());
    assert!(item.is_checked());
    assert_eq!(item.checked_state(), Some(true));
    assert!(item.is_alternate());
    assert!(!item.is_about());
    assert!(!item.is_separator());
    assert!(!item.is_submenu());
    assert!(item.children().is_none());
    assert!(item.action().is_some());

    let plain = MenuItem::new("Open", |s: &mut State, _| s.hits.push("open"));
    assert_eq!(plain.location(), &MenuLocation::App);
    assert_eq!(plain.checked_state(), None);
    assert!(!plain.is_checked());

    let unchecked = MenuItem::new("Wrap", |s: &mut State, _| s.hits.push("wrap")).checked(false);
    assert_eq!(unchecked.checked_state(), Some(false));
    assert!(!unchecked.is_checked());

    let disabled = MenuItem::new("Print", |s: &mut State, _| s.hits.push("print")).enabled(false);
    let sep: MenuItem<State> = MenuItem::separator().dock();
    assert_eq!(sep.location(), &MenuLocation::Dock);
    assert!(sep.is_separator());
    assert!(sep.action().is_none());

    let about = MenuItem::about("About App", |s: &mut State, _| s.hits.push("about"));
    assert!(about.is_about());

    let sub = MenuItem::submenu("Export", [plain]);
    assert!(sub.is_submenu());
    assert_eq!(sub.children().map(<[MenuItem<State>]>::len), Some(1));
    assert!(sub.action().is_none());

    let mut rt = crate::Runtime::new(State::default(), |_, _| el(), (100.0, 100.0), crate::Env::default());
    rt.update(|s, tx| {
        assert!(item.invoke(s, tx));
        assert!(!disabled.invoke(s, tx));
        assert!(!sep.invoke(s, tx));
        assert!(!sub.invoke(s, tx));
        if let Some(act) = unchecked.action() {
            act.call(s, tx);
        }
    });
    assert_eq!(rt.state.hits, ["save", "wrap"]);
}

#[test]
fn menu_guard_has_native_menubar_requires_live_attached_bar() {
    let headless_app = crate::App::new(crate::AppSpec::new("MenuGuardHeadless", (200.0, 100.0), || (), |_, _| el()))
        .menu_item(MenuItem::new("Open", |_, _| {}).id("open").menu("File"));
    let headless = MenuGuard::attach(&headless_app.shared, true);
    assert!(!headless.has_native_menubar(), "headless runs never report an attached native menubar");
    drop(headless);

    let live_app = crate::App::new(crate::AppSpec::new("MenuGuardLive", (200.0, 100.0), || (), |_, _| el()));
    let live = MenuGuard::attach(&live_app.shared, false);
    assert_eq!(
        live.has_native_menubar(),
        cfg!(target_os = "macos"),
        "without an attached Win32 menu bar, only live macOS reports a native menubar",
    );
}

fn verify_late_set_menu_after_attach() {
    let app = crate::App::new(crate::AppSpec::new(
        "LateMenu",
        (200.0, 100.0),
        || 0u32,
        |_, _| el(),
    ));
    let handle = app.handle();
    let mut guard = MenuGuard::attach(&app.shared, true);
    guard.drain();
    handle
        .set_menu([MenuItem::new("Bump", |s: &mut u32, _| *s += 7)
            .id("bump")
            .menu("File")])
        .expect("late set_menu succeeds while guard is attached");
    guard.drain();
    guard
        .fire("bump")
        .expect("late-installed item fires through HubCore dispatch");
    let mut state = 0u32;
    for update in app.shared.take().updates {
        update(&mut state, &mut crate::Tx::default());
    }
    assert_eq!(state, 7);
    drop(guard);
    let expected = if NATIVE_SUPPORTED {
        MenuError::NotRunning
    } else {
        MenuError::Unsupported
    };
    assert_eq!(
        handle.set_menu([MenuItem::new("AfterDrop", |_: &mut u32, _| {}).id("after")]),
        Err(expected),
        "dropping MenuGuard returns presence to Absent",
    );
    assert_eq!(
        fire(&app.shared, "bump"),
        Err(MenuError::NotRunning),
        "fire reports NotRunning after MenuGuard drops",
    );
}

#[test]
fn late_set_menu_after_attach_installs_dispatch_and_runs_actions() {
    verify_late_set_menu_after_attach();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
#[ignore = "invoked in an isolated child process by late_set_menu_transitions_from_unregistered_hook"]
fn late_set_menu_cold_child() {
    assert!(
        !native_menu_hook_registered(),
        "fresh process must start with NATIVE_MENU_HOOK unregistered"
    );
    let app = crate::App::new(crate::AppSpec::new(
        "ColdLateMenu",
        (200.0, 100.0),
        || 0u32,
        |_, _| el(),
    ));
    let handle = app.handle();
    let mut guard = MenuGuard::attach(&app.shared, true);
    guard.drain();
    assert!(
        !native_menu_hook_registered(),
        "attaching and draining an empty MenuGuard must not register NATIVE_MENU_HOOK"
    );
    handle
        .set_menu([MenuItem::new("Bump", |s: &mut u32, _| *s += 7)
            .id("bump")
            .menu("File")])
        .expect("late set_menu succeeds from unregistered attach");
    assert!(
        native_menu_hook_registered(),
        "late AppHandle::set_menu must register NATIVE_MENU_HOOK"
    );
    guard.drain();
    guard
        .fire("bump")
        .expect("late-installed item fires through HubCore dispatch");
    let mut state = 0u32;
    for update in app.shared.take().updates {
        update(&mut state, &mut crate::Tx::default());
    }
    assert_eq!(state, 7);
    drop(guard);
    assert_eq!(
        fire(&app.shared, "bump"),
        Err(MenuError::NotRunning),
        "fire reports NotRunning after MenuGuard drops",
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
#[ignore = "invoked in an isolated child process by standard_menus_builder_registers_hook_from_cold_process"]
fn standard_menus_cold_child() {
    assert!(
        !native_menu_hook_registered(),
        "fresh process must start with NATIVE_MENU_HOOK unregistered"
    );
    let _app = crate::App::new(crate::AppSpec::new(
        "StdMenus",
        (200.0, 100.0),
        || (),
        |_, _| el(),
    ))
    .standard_menus();
    assert!(
        native_menu_hook_registered(),
        "App::standard_menus must register NATIVE_MENU_HOOK"
    );
}

#[cfg(not(target_arch = "wasm32"))]
fn run_isolated_hook_child(test_name: &str) {
    let exe = std::env::current_exe().expect("test binary path");
    let out = std::process::Command::new(exe)
        .args(["--exact", test_name, "--ignored", "--nocapture"])
        .output()
        .expect("spawn isolated native_menu hook test");
    assert!(
        out.status.success(),
        "isolated hook test {test_name} failed:
stdout:
{}
stderr:
{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn late_set_menu_transitions_from_unregistered_hook() {
    run_isolated_hook_child("native_menu::fallback_tests::late_set_menu_cold_child");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn standard_menus_builder_registers_hook_from_cold_process() {
    run_isolated_hook_child("native_menu::fallback_tests::standard_menus_cold_child");
}

#[test]
fn app_menu_title_syncs_to_cx_and_invalidates_view_and_memos() {
    use std::cell::Cell;
    use std::rc::Rc;

    struct State {
        memo_builds: Rc<Cell<usize>>,
    }

    fn view(s: &State, cx: &mut crate::Cx<State>) -> crate::El {
        let key = cx.app_menu_title().unwrap_or("none").to_owned();
        let m = s.memo_builds.clone();
        crate::col()
            .child(el().key(format!("title-{key}")).size(40.0, 20.0))
            .child(crate::memo("app-title-memo", 0u64, move || {
                m.set(m.get() + 1);
                el().key("memo-inner").size(20.0, 10.0)
            }))
    }

    let app = crate::App::new(crate::AppSpec::new("AppMenuTitle", (200.0, 100.0), || (), |_, _| el()))
        .app_menu_title("  Rune  ");
    let handle = app.handle();
    let mut guard = MenuGuard::attach(&app.shared, true);

    let memo_builds = Rc::new(Cell::new(0usize));
    let mut rt = crate::Runtime::new(
        State { memo_builds: memo_builds.clone() },
        view,
        (200.0, 100.0),
        crate::Env::default(),
    );
    rt.frame(0.0);
    assert_eq!(rt.app_menu_title(), None);
    assert!(rt.find("title-none").is_some());
    assert_eq!(memo_builds.get(), 1);

    // Syncing startup `App::app_menu_title` trims whitespace and rebuilds view + memo.
    assert!(guard.sync_app_menu_title(rt.core_mut()));
    assert_eq!(rt.app_menu_title(), Some("Rune"));
    rt.frame(1.0 / 60.0);
    assert!(rt.find("title-Rune").is_some());
    assert_eq!(memo_builds.get(), 2);

    // Re-syncing without changes is a no-op and preserves memo cache.
    assert!(!guard.sync_app_menu_title(rt.core_mut()));
    rt.frame(2.0 / 60.0);
    assert_eq!(memo_builds.get(), 2);

    // Runtime `AppHandle::set_app_menu_title` updates `Cx::app_menu_title` and invalidates memo.
    handle.set_app_menu_title(Some("Studio".into()));
    assert!(guard.sync_app_menu_title(rt.core_mut()));
    assert_eq!(rt.app_menu_title(), Some("Studio"));
    rt.frame(3.0 / 60.0);
    assert!(rt.find("title-Studio").is_some());
    assert_eq!(memo_builds.get(), 3);

    // Whitespace-only clears back to None; redundant None is a no-op.
    handle.set_app_menu_title(Some("  \t\n ".into()));
    assert!(guard.sync_app_menu_title(rt.core_mut()));
    assert_eq!(rt.app_menu_title(), None);
    rt.frame(4.0 / 60.0);
    assert!(rt.find("title-none").is_some());
    assert_eq!(memo_builds.get(), 4);

    handle.set_app_menu_title(None);
    assert!(!guard.sync_app_menu_title(rt.core_mut()));
}

#[test]
fn headless_runtime_propagates_startup_and_runtime_app_menu_title() {
    let app = crate::App::new(crate::AppSpec::new(
        "HeadlessTitle",
        (200.0, 100.0),
        || (),
        |_, cx| el().key(cx.app_menu_title().unwrap_or("none")).size(40.0, 20.0),
    ))
    .app_menu_title("  Rune  ");
    let handle = app.handle();
    let mut rt = app.headless_runtime((200.0, 100.0), crate::Env::default());
    rt.frame(0.0);
    assert_eq!(rt.app_menu_title(), Some("Rune"));
    assert!(rt.find("Rune").is_some());

    handle.set_app_menu_title(Some("Studio".into()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.app_menu_title(), Some("Studio"));
    assert!(rt.find("Studio").is_some());

    handle.set_app_menu_title(Some("   ".into()));
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.app_menu_title(), None);
    assert!(rt.find("none").is_some());
}
