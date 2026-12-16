//! Native menu acceptance probe. stdin commands: status, disable, enable, clear, quit.
use rune::{App, AppHandle, AppSpec, MenuItem, Tx, text};
use std::io::{BufRead, Write};

struct State { count: u32, thread: std::thread::ThreadId, handle: Option<AppHandle<State>> }
fn fired(s: &mut State, _: &mut Tx) {
    assert_eq!(s.thread, std::thread::current().id());
    s.count += 1;
    s.handle.as_ref().unwrap().set_menu(items(true, true)).unwrap();
    println!("FIRED {}", s.count); std::io::stdout().flush().unwrap();
}
fn items(enabled: bool, checked: bool) -> Vec<MenuItem<State>> {
    vec![MenuItem::new("Open Quick Panel", fired).id("quick").key_equivalent("cmd+alt+shift+k".parse().unwrap()).enabled(enabled).checked(checked),
        MenuItem::new("Named Quick Panel", fired).id("named").menu("Rune Tools"),
        MenuItem::separator().menu("Rune Tools"),
        MenuItem::new("Named Settings", fired).id("named-settings").menu("Rune Tools"),
        MenuItem::new("Dock Quick Panel", fired).id("dock").dock()]
}
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn native_status() {
    use rune_objc::app_kit::{NSApplication, NSMenu};
    use rune_objc::foundation::NSThread;
    use rune_objc::{BOOL, Retained, from_objc_bool, msg_send, sel};
    assert!(NSThread::is_main_thread(), "must run on the main thread");
    // SAFETY: Invoked through AppHandle::update on the main app thread; returned menus are retained.
    unsafe {
        let app = NSApplication::shared_application();
        let root = app.main_menu().unwrap();
        let menu = root.item_at_index(0).unwrap().submenu().unwrap();
        let titles: Vec<_> = (0..menu.number_of_items()).filter_map(|i| menu.item_at_index(i)).map(|i| i.title().to_string()).collect();
        assert!(titles.iter().any(|t| t.starts_with("Quit ")), "default Quit missing: {titles:?}");
        assert!(titles.iter().any(|t| t.starts_with("Hide ")), "default Hide missing");
        let quick = (0..menu.number_of_items()).filter_map(|i| menu.item_at_index(i)).find(|i| i.title().to_string() == "Open Quick Panel");
        if let Some(item) = quick {
            let enabled: BOOL = msg_send![&item, isEnabled];
            println!("NATIVE enabled={} checked={}", from_objc_bool(enabled), item.state() == 1);
        } else { println!("NATIVE cleared"); }
        if let Some(tools) = (0..root.number_of_items()).filter_map(|i| root.item_at_index(i)).find(|i| i.title().to_string() == "Rune Tools").and_then(|i| i.submenu()) {
            let items: Vec<_> = (0..tools.number_of_items()).filter_map(|i| tools.item_at_index(i)).collect();
            let separators: Vec<_> = items.iter().enumerate().filter(|(_, i)| i.is_separator_item()).map(|(n, _)| n).collect();
            println!("NAMED items={} separators={separators:?}", items.len());
        }
        let delegate = app.delegate();
        let delegate_ptr = delegate.as_ref().map_or(std::ptr::null_mut(), Retained::as_ptr);
        let responds: BOOL = msg_send![delegate_ptr, respondsToSelector: sel!(applicationDockMenu:)];
        assert!(from_objc_bool(responds));
        let dock_raw: *mut NSMenu = msg_send![delegate_ptr, applicationDockMenu: app.as_ptr()];
        let dock = Retained::retain_raw(dock_raw);
        println!("DOCK items={}", dock.map_or(0, |m| m.number_of_items()));
        println!("DEFAULTS preserved");
    }
}
#[cfg(not(target_os = "macos"))]
fn native_status() {}
fn main() {
    let mut app = App::new(AppSpec::new("Rune menu probe", (320.0, 120.0),
        || State { count: 0, thread: std::thread::current().id(), handle: None },
        |s, _| text(format!("menu count={}", s.count))));
    for item in items(true, false) { app = app.menu_item(item); }
    let handle = app.handle(); let shared = handle.clone();
    handle.update(move |s, _| {
        assert!(shared.take_menu_errors().is_empty());
        s.handle = Some(shared);
        println!("READY"); std::io::stdout().flush().unwrap();
    });
    if !std::env::args().any(|a| a == "--tree") {
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines() {
                let Ok(command) = line else { break };
                match command.as_str() {
                    "disable" => { handle.set_menu(items(false, true)).unwrap(); },
                    "enable" => { handle.set_menu(items(true, true)).unwrap(); },
                    "clear" => { handle.set_menu([]).unwrap(); },
                    "status" => handle.update(|s, _| {
                        native_status(); println!("COUNT {}", s.count); println!("STATUS"); std::io::stdout().flush().unwrap();
                    }),
                    "quit" => break,
                    _ => panic!("unknown command"),
                }
            }
            handle.quit();
        });
    }
    app.run();
}
