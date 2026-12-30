//! Main-thread AppKit menu assertions, without opening a window or running an event loop.
use rune_shell::native_menu::default_macos;

#[allow(unsafe_code)]
pub fn main() {
    use rune_objc::app_kit::{NSApplication, NSApplicationActivationPolicy, NSEventModifierFlags as Flags, NSMenu, NSMenuItem};
    use rune_objc::foundation::{NSProcessInfo, NSThread};
    use rune_objc::{AnyObject, BOOL, NSString, Retained, Sel, from_objc_bool, msg_send, sel};
    assert!(NSThread::is_main_thread(), "must run on the main thread");
    // SAFETY: verified above to run on the macOS main thread.
    let app = unsafe { NSApplication::shared_application() };
    app.set_activation_policy(NSApplicationActivationPolicy::Accessory);
    // SAFETY: This dedicated main-thread process owns every menu. It never opens a
    // window, activates, or dispatches any menu selector.
    unsafe {
        let item_action = |item: &NSMenuItem| -> Option<Sel> { msg_send![item, action] };
        let item_mods = |item: &NSMenuItem| -> Flags { msg_send![item, keyEquivalentModifierMask] };
        let item_has_target = |item: &NSMenuItem| -> bool {
            let target: *mut AnyObject = msg_send![item, target];
            !target.is_null()
        };
        let item_hidden = |item: &NSMenuItem| -> bool {
            let hidden: BOOL = msg_send![item, isHidden];
            from_objc_bool(hidden)
        };
        let services_menu = |app: &NSApplication| -> Option<Retained<NSMenu>> {
            let raw: *mut NSMenu = msg_send![app, servicesMenu];
            Retained::retain_raw(raw)
        };
        let make_item = |title: &str, action: Option<Sel>, key: &str| {
            NSMenuItem::with_title_action_key_equivalent(&NSString::from_str(title), action, &NSString::from_str(key))
        };

        app.set_main_menu(None);
        let root = default_macos::ensure_objc(&app);
        let menu = root.item_at_index(0).unwrap().submenu().unwrap();
        let name = NSProcessInfo::process_info().process_name().to_string();
        let titles: Vec<_> = (0..menu.number_of_items()).map(|i| menu.item_at_index(i).unwrap().title().to_string()).collect();
        assert_eq!(titles, [format!("About {name}"), "".into(), "Services".into(), format!("Hide {name}"),
            "Hide Others".into(), "Show All".into(), "".into(), format!("Quit {name}")]);
        let command = Flags::Command;
        for (index, selector, key, modifiers) in [
            (0, sel!(orderFrontStandardAboutPanel:), "", command),
            (3, sel!(hide:), "h", command),
            (4, sel!(hideOtherApplications:), "h", command | Flags::Option),
            (5, sel!(unhideAllApplications:), "", command),
            (7, sel!(terminate:), "q", command),
        ] {
            let item = menu.item_at_index(index).unwrap();
            assert_eq!(item_action(&item), Some(selector));
            assert_eq!(item.key_equivalent().to_string(), key);
            assert_eq!(item_mods(&item), modifiers);
        }
        let services = services_menu(&app).unwrap();
        let first_services_item = menu.item_at_index(2).unwrap();
        assert!(std::ptr::eq(services.as_ptr(), first_services_item.submenu().unwrap().as_ptr()));
        assert_eq!(root.number_of_items(), 1, "no Edit menu intercepts Rune text commands");
        assert_eq!(app.activation_policy(), NSApplicationActivationPolicy::Accessory);

        // Repeated promotion preserves the root and any custom items added after it.
        let custom = NSMenuItem::new();
        custom.set_title(&NSString::from_str("Custom action"));
        menu.insert_item_at_index(&custom, 0);
        for _ in 0..2 {
            let current = default_macos::ensure_objc(&app);
            assert!(std::ptr::eq(current.as_ptr(), root.as_ptr()));
            assert_eq!(menu.number_of_items(), 9);
            assert!(std::ptr::eq(menu.item_at_index(0).unwrap().as_ptr(), custom.as_ptr()));
        }
        // An app's preexisting menu always wins, including an intentionally empty one.
        let supplied: Retained<NSMenu> = NSMenu::new();
        app.set_main_menu(Some(&supplied));
        assert!(std::ptr::eq(default_macos::ensure_objc(&app).as_ptr(), supplied.as_ptr()));
        assert_eq!(supplied.number_of_items(), 0);
        let top = NSMenuItem::new();
        top.set_title(&NSString::from_str("App-owned menu"));
        supplied.add_item(&top);
        assert!(std::ptr::eq(default_macos::ensure_objc(&app).as_ptr(), supplied.as_ptr()));
        assert_eq!(supplied.number_of_items(), 1);
        assert!(std::ptr::eq(services_menu(&app).unwrap().as_ptr(), services.as_ptr()));
        assert!(!default_macos::is_winit_default_objc(&app), "an app-owned menu bar gets no standard items");

        // A regular app's default menu bar takes the standard Edit and Window items.
        app.set_main_menu(None);
        let root = default_macos::ensure_objc(&app);
        assert!(default_macos::is_winit_default_objc(&app));
        default_macos::add_standard_objc(&app);
        let s = |t: &str| t.to_owned();
        let tops = |root: &NSMenu| (0..root.number_of_items()).map(|i| root.item_at_index(i).unwrap().title().to_string()).collect::<Vec<_>>();
        let plan = |menu: &NSMenu| (0..menu.number_of_items()).map(|i| {
            let item = menu.item_at_index(i).unwrap();
            if item.is_separator_item() { return (s("-"), None, s(""), command, true); }
            (item.title().to_string(), item_action(&item).map(|a| a.name().to_string_lossy().into_owned()), item.key_equivalent().to_string(),
                item_mods(&item), !item_has_target(&item))
        }).collect::<Vec<_>>();
        assert_eq!(&tops(&root)[1..], ["Edit", "Window"]);
        let shift = command | Flags::Shift;
        assert_eq!(plan(&root.item_at_index(1).unwrap().submenu().unwrap()), [
            (s("Undo"), Some(s("undo:")), s("z"), command, true),
            (s("Redo"), Some(s("redo:")), s("z"), shift, true),
            (s("-"), None, s(""), command, true),
            (s("Cut"), Some(s("cut:")), s("x"), command, true),
            (s("Copy"), Some(s("copy:")), s("c"), command, true),
            (s("Paste"), Some(s("paste:")), s("v"), command, true),
            (s("Select All"), Some(s("selectAll:")), s("a"), command, true),
            (s("-"), None, s(""), command, true),
            (s("Start Dictation…"), Some(s("startDictation:")), s(""), command, true),
            (s("Emoji & Symbols"), Some(s("orderFrontCharacterPalette:")), s(" "), command | Flags::Control, true),
        ]);
        assert_eq!(plan(&root.item_at_index(2).unwrap().submenu().unwrap()), [
            (s("Minimize"), Some(s("performMiniaturize:")), s("m"), command, true),
            (s("Zoom"), Some(s("performZoom:")), s(""), command, true),
            (s("Close"), Some(s("performClose:")), s("w"), command, true),
            (s("-"), None, s(""), command, true),
            (s("Bring All to Front"), Some(s("arrangeInFront:")), s(""), command, true),
        ]);
        assert_eq!(root.item_at_index(0).unwrap().submenu().unwrap().number_of_items(), 8, "the app menu is untouched");
        default_macos::add_standard_objc(&app);
        assert_eq!(tops(&root).len(), 3, "adding twice changes nothing");
        assert_eq!(root.item_at_index(2).unwrap().submenu().unwrap().number_of_items(), 5);
        // An app's own Edit item goes before the system items, which stay last as in AppKit's Edit menu.
        let edit_menu = root.item_at_index(1).unwrap().submenu().unwrap();
        let find = make_item("Find", Some(sel!(runeMenuAction:)), "f");
        default_macos::adding_objc(&app, || edit_menu.add_item(&find));
        let edit_titles: Vec<_> = plan(&edit_menu).into_iter().map(|e| e.0).collect();
        assert_eq!(&edit_titles[6..], ["Select All", "Find", "-", "Start Dictation…", "Emoji & Symbols"]);
        edit_menu.remove_item(&find);
        default_macos::sync_standard_objc(&app);
        // AppKit ends the launch of an app that has an Edit menu by then with a separator and
        // AutoFill at its end: AutoFill joins the system items where every Mac app has it, and
        // stays there when the app adds its own.
        let autofill = make_item("AutoFill", None, "");
        let _: () = msg_send![&autofill, setIdentifier: NSString::from_str("_NSMenuItemAutoFillIdentifier").as_objc_ptr()];
        let appkit_separator = NSMenuItem::separator_item();
        edit_menu.add_item(&appkit_separator);
        edit_menu.add_item(&autofill);
        default_macos::sync_standard_objc(&app);
        let edit_titles: Vec<_> = plan(&edit_menu).into_iter().map(|e| e.0).collect();
        assert_eq!(&edit_titles[6..], ["Select All", "-", "AutoFill", "Start Dictation…", "Emoji & Symbols"]);
        default_macos::adding_objc(&app, || edit_menu.add_item(&find));
        let edit_titles: Vec<_> = plan(&edit_menu).into_iter().map(|e| e.0).collect();
        assert_eq!(&edit_titles[6..], ["Select All", "Find", "-", "AutoFill", "Start Dictation…", "Emoji & Symbols"]);
        edit_menu.remove_item(&find);
        edit_menu.remove_item(&autofill);
        default_macos::sync_standard_objc(&app);
        assert_eq!(plan(&edit_menu).len(), 10, "the Edit menu is as it was");

        // An app's custom menus take the Mac order around the standard ones, and an item of
        // its own with a standard equivalent takes it from the standard item, set before or after.
        let key_of = |root: &NSMenu, menu: &str, title: &str| {
            let menu = (0..root.number_of_items()).filter_map(|i| root.item_at_index(i)).find(|i| i.title().to_string() == menu).unwrap().submenu().unwrap();
            (0..menu.number_of_items()).filter_map(|i| menu.item_at_index(i)).find(|i| i.title().to_string() == title).unwrap().key_equivalent().to_string()
        };
        let (file_top, file) = default_macos::add_top_objc(&root, "File");
        let (view_top, _) = default_macos::add_top_objc(&root, "View");
        let (help_top, _) = default_macos::add_top_objc(&root, "Help");
        assert_eq!(&tops(&root)[1..], ["File", "Edit", "View", "Window", "Help"]);
        let close_tab = make_item("Close Tab", Some(sel!(runeMenuAction:)), "w");
        default_macos::adding_objc(&app, || file.add_item(&close_tab));
        assert_eq!(close_tab.key_equivalent().to_string(), "w", "AppKit keeps the custom item's ⌘W");
        assert_eq!(key_of(&root, "Window", "Close"), "", "Close Tab ⌘W wins");
        assert_eq!(key_of(&root, "Window", "Minimize"), "m");
        let paste_plain = make_item("Paste Plain", Some(sel!(runeMenuAction:)), "V");
        paste_plain.set_key_equivalent_modifier_mask(command | Flags::Option);
        default_macos::adding_objc(&app, || file.add_item(&paste_plain));
        assert_eq!(key_of(&root, "Edit", "Paste"), "v", "⌥⇧⌘V isn't ⌘V");
        file.remove_item(&close_tab);
        file.remove_item(&paste_plain);
        for top in [&file_top, &view_top, &help_top] { default_macos::remove_top_if_empty_objc(&root, top); }
        default_macos::sync_standard_objc(&app);
        assert_eq!(&tops(&root)[1..], ["Edit", "Window"]);
        assert_eq!(key_of(&root, "Window", "Close"), "w", "Close gets ⌘W back");
        // Set before the standard items: the custom item still wins, and its menu, shared
        // with them, outlives it.
        app.set_main_menu(None);
        let root = default_macos::ensure_objc(&app);
        let (window_top, window) = default_macos::add_top_objc(&root, "Window");
        let close_all = make_item("Close All", Some(sel!(runeMenuAction:)), "w");
        default_macos::adding_objc(&app, || window.add_item(&close_all));
        default_macos::add_standard_objc(&app);
        assert_eq!(&tops(&root)[1..], ["Edit", "Window"]);
        assert_eq!(close_all.key_equivalent().to_string(), "w");
        assert_eq!(key_of(&root, "Window", "Close"), "");
        window.remove_item(&close_all);
        default_macos::remove_top_if_empty_objc(&root, &window_top);
        default_macos::sync_standard_objc(&app);
        assert_eq!(&tops(&root)[1..], ["Edit", "Window"], "the shared menu stays for the standard items");
        assert_eq!(plan(&window).into_iter().map(|e| (e.0, e.2)).collect::<Vec<_>>(), [(s("Minimize"), s("m")), (s("Zoom"), s("")), (s("Close"), s("w")), (s("-"), s("")), (s("Bring All to Front"), s(""))]);

        // An app's own Edit menu keeps its items; only missing actions join it.
        app.set_main_menu(None);
        let supplied: Retained<NSMenu> = NSMenu::new();
        let edit_top = NSMenuItem::new();
        edit_top.set_title(&NSString::from_str("Edit"));
        let edit = NSMenu::new();
        let own_copy = make_item("Copy Link", Some(sel!(copy:)), "c");
        edit.add_item(&own_copy);
        edit_top.set_submenu(Some(&edit));
        supplied.add_item(&edit_top);
        app.set_main_menu(Some(&supplied));
        default_macos::add_standard_objc(&app);
        assert_eq!(tops(&supplied), ["Edit", "Window"]);
        let edit_titles: Vec<_> = plan(&edit).into_iter().map(|e| e.0).collect();
        assert_eq!(edit_titles, ["Copy Link", "Undo", "Redo", "-", "Cut", "Paste", "Select All", "-", "Start Dictation…", "Emoji & Symbols"]);

        // An accessory app's standard items wait without Quit until its Dock icon shows.
        app.set_main_menu(None);
        default_macos::add_standard_objc(&app);
        let root = app.main_menu().unwrap();
        let app_menu = root.item_at_index(0).unwrap().submenu().unwrap();
        assert_eq!(app_menu.number_of_items(), 0, "no Quit or terminate: for an accessory app");
        assert!(!default_macos::is_winit_default_objc(&app));
        let terminate = |root: &NSMenu| (0..root.number_of_items()).filter_map(|i| root.item_at_index(i).unwrap().submenu())
            .any(|m| (0..m.number_of_items()).any(|i| item_action(&m.item_at_index(i).unwrap()) == Some(sel!(terminate:))));
        assert!(!terminate(&root));
        for _ in 0..2 {
            default_macos::promote_objc(&app);
            assert!(std::ptr::eq(app.main_menu().unwrap().as_ptr(), root.as_ptr()));
            assert_eq!(app_menu.number_of_items(), 8, "showing the Dock icon adds winit's app menu, once");
        }
        assert!(terminate(&root));
        assert_eq!(app.activation_policy(), NSApplicationActivationPolicy::Accessory);

        // Built-in Quit yields ⌘Q to a custom item (and restores it on removal), while other
        // modifiers (⇧⌘Q, ⌥⌘Q) leave Quit's ⌘Q alone.
        let quit_item = |menu: &NSMenu| (0..menu.number_of_items()).filter_map(|i| menu.item_at_index(i))
            .find(|i| item_action(i) == Some(sel!(terminate:))).unwrap();
        let about_item = |menu: &NSMenu| (0..menu.number_of_items()).filter_map(|i| menu.item_at_index(i))
            .find(|i| item_action(i) == Some(sel!(orderFrontStandardAboutPanel:))).unwrap();
        assert_eq!(quit_item(&app_menu).key_equivalent().to_string(), "q");
        let close_all_q = make_item("Close Windows", Some(sel!(runeMenuAction:)), "q");
        default_macos::adding_objc(&app, || app_menu.insert_item_at_index(&close_all_q, 1));
        assert_eq!(close_all_q.key_equivalent().to_string(), "q", "custom ⌘Q keeps its key equivalent");
        assert_eq!(quit_item(&app_menu).key_equivalent().to_string(), "", "built-in Quit yields ⌘Q");
        app_menu.remove_item(&close_all_q);
        default_macos::sync_standard_objc(&app);
        assert_eq!(quit_item(&app_menu).key_equivalent().to_string(), "q", "built-in Quit restores ⌘Q");
        let shift_q = make_item("Force Close", Some(sel!(runeMenuAction:)), "Q");
        default_macos::adding_objc(&app, || app_menu.insert_item_at_index(&shift_q, 1));
        assert_eq!(quit_item(&app_menu).key_equivalent().to_string(), "q", "⇧⌘Q does not steal ⌘Q from Quit");
        app_menu.remove_item(&shift_q);
        default_macos::sync_standard_objc(&app);

        // Winit's untagged (tag == 0) nil-target terminate: in the app menu yields and restores ⌘Q too.
        app.set_main_menu(None);
        let winit_root = NSMenu::new();
        let winit_top = NSMenuItem::new();
        let winit_app = NSMenu::new();
        let winit_quit = make_item("Quit test", Some(sel!(terminate:)), "q");
        winit_app.add_item(&winit_quit);
        winit_top.set_submenu(Some(&winit_app));
        winit_root.add_item(&winit_top);
        app.set_main_menu(Some(&winit_root));
        let custom_q = make_item("Close", Some(sel!(runeMenuAction:)), "q");
        default_macos::adding_objc(&app, || winit_app.insert_item_at_index(&custom_q, 0));
        assert_eq!(custom_q.key_equivalent().to_string(), "q");
        assert_eq!(winit_quit.key_equivalent().to_string(), "", "winit's untagged Quit yields ⌘Q");
        winit_app.remove_item(&custom_q);
        default_macos::sync_standard_objc(&app);
        assert_eq!(winit_quit.key_equivalent().to_string(), "q", "winit's untagged Quit restores ⌘Q");

        // Custom About (ABOUT_REPLACEMENT) hides the standard About item and restores it on clear.
        app.set_main_menu(None);
        let root = default_macos::ensure_objc(&app);
        let app_menu = root.item_at_index(0).unwrap().submenu().unwrap();
        let std_about = about_item(&app_menu);
        assert!(!item_hidden(&std_about));
        let custom_about = make_item("About Custom", Some(sel!(runeMenuAction:)), "");
        custom_about.set_tag(default_macos::ABOUT_REPLACEMENT);
        default_macos::adding_objc(&app, || app_menu.insert_item_at_index(&custom_about, 0));
        assert!(std::ptr::eq(app_menu.item_at_index(0).unwrap().as_ptr(), custom_about.as_ptr()), "custom About sits at index 0");
        assert!(item_hidden(&std_about), "standard About is hidden while custom About is installed");
        // Relabel leaves the custom About title untouched.
        default_macos::relabel_objc(&app);
        assert_eq!(custom_about.title().to_string(), "About Custom");
        app_menu.remove_item(&custom_about);
        default_macos::sync_standard_objc(&app);
        assert!(!item_hidden(&std_about), "standard About is restored when custom About is cleared");

        // Accessory app with custom About and custom ⌘Q preserves both across Dock-icon promotion.
        app.set_main_menu(None);
        default_macos::add_standard_objc(&app);
        let root = app.main_menu().unwrap();
        let app_menu = root.item_at_index(0).unwrap().submenu().unwrap();
        let pre_about = make_item("About Accessory", Some(sel!(runeMenuAction:)), "");
        pre_about.set_tag(default_macos::ABOUT_REPLACEMENT);
        let pre_q = make_item("Close Window", Some(sel!(runeMenuAction:)), "q");
        default_macos::adding_objc(&app, || {
            app_menu.insert_item_at_index(&pre_about, 0);
            app_menu.insert_item_at_index(&pre_q, 1);
        });
        for _ in 0..2 {
            default_macos::promote_objc(&app);
            assert_eq!(pre_q.key_equivalent().to_string(), "q", "custom ⌘Q survives Dock promotion");
            assert_eq!(quit_item(&app_menu).key_equivalent().to_string(), "", "promoted Quit yields ⌘Q");
            assert!(item_hidden(&about_item(&app_menu)), "promoted standard About is hidden behind custom About");
            assert!(std::ptr::eq(app_menu.item_at_index(0).unwrap().as_ptr(), pre_about.as_ptr()));
        }
        app_menu.remove_item(&pre_about);
        app_menu.remove_item(&pre_q);
        default_macos::sync_standard_objc(&app);
        assert_eq!(quit_item(&app_menu).key_equivalent().to_string(), "q", "promoted Quit restores ⌘Q after clear");
        assert!(!item_hidden(&about_item(&app_menu)), "promoted standard About restores after clear");

        // A key equivalent inside a nested submenu still yields standard ⌘W and restores it on removal,
        // and relabeling leaves a custom submenu in the app menu untouched.
        let nested_sub = NSMenu::new();
        let nested_close = make_item("Close Session", Some(sel!(runeMenuAction:)), "w");
        nested_sub.add_item(&nested_close);
        let custom_sub_title = format!("Attach {name}");
        let nested_top = NSMenuItem::new();
        nested_top.set_title(&NSString::from_str(&custom_sub_title));
        nested_top.set_submenu(Some(&nested_sub));
        default_macos::adding_objc(&app, || app_menu.insert_item_at_index(&nested_top, 1));
        assert_eq!(key_of(&root, "Window", "Close"), "", "nested submenu ⌘W wins over standard Close");
        default_macos::relabel_objc(&app);
        assert_eq!(nested_top.title().to_string(), custom_sub_title, "relabel leaves custom app-menu submenu title intact");
        app_menu.remove_item(&nested_top);
        default_macos::sync_standard_objc(&app);
        assert_eq!(key_of(&root, "Window", "Close"), "w", "standard Close restores ⌘W after nested submenu removal");
        app.set_main_menu(None);

        // Re-setting menus keeps the app's View items ahead of an AppKit-injected trailing item
        // (such as Enter Full Screen), while `after` items and the app menu keep their own rules.
        use rune_shell::native_menu::{Description, EntryKind, ItemMeta, Location, macos};
        let mut native = macos::Native::new().expect("main-thread Native");
        let sink: macos::Sink = std::sync::Arc::new(|_| {});
        let menu_desc = |title: &str, location: Location, after: Option<&str>| {
            let mut meta = ItemMeta::new(title.to_owned());
            meta.location = location;
            meta.after = after.map(str::to_owned);
            Description { meta, kind: EntryKind::Action }
        };
        let view_items = [
            menu_desc("Light", Location::Named("View".into()), None),
            menu_desc("Dark", Location::Named("View".into()), None),
            menu_desc("Next Page", Location::Named("View".into()), None),
            menu_desc("Settings", Location::App, None),
        ];
        native.set(&view_items, sink.clone()).expect("first Native::set");
        let root = app.main_menu().expect("main menu");
        let view_menu = (0..root.number_of_items())
            .filter_map(|i| root.item_at_index(i))
            .find(|i| default_macos::name(i) == "View")
            .and_then(|i| i.submenu())
            .expect("View menu");
        let full_screen = make_item("Enter Full Screen", Some(sel!(toggleFullScreen:)), "f");
        view_menu.add_item(&full_screen);
        let menu_titles = |menu: &NSMenu| -> Vec<String> {
            (0..menu.number_of_items())
                .filter_map(|i| menu.item_at_index(i))
                .map(|i| i.title().to_string())
                .collect()
        };
        assert_eq!(menu_titles(&view_menu), ["Light", "Dark", "Next Page", "Enter Full Screen"]);
        for _ in 0..2 {
            native.set(&view_items, sink.clone()).expect("repeat Native::set");
            assert_eq!(menu_titles(&view_menu), ["Light", "Dark", "Next Page", "Enter Full Screen"]);
        }
        let with_after = [
            menu_desc("Light", Location::Named("View".into()), None),
            menu_desc("Dark", Location::Named("View".into()), None),
            menu_desc("Next Page", Location::Named("View".into()), None),
            menu_desc("After Full Screen", Location::Named("View".into()), Some("toggleFullScreen:")),
            menu_desc("Settings", Location::App, None),
        ];
        for _ in 0..2 {
            native.set(&with_after, sink.clone()).expect("Native::set with after");
            assert_eq!(
                menu_titles(&view_menu),
                ["Light", "Dark", "Next Page", "Enter Full Screen", "After Full Screen"],
            );
        }
        let app_menu = root.item_at_index(0).unwrap().submenu().unwrap();
        assert_eq!(app_menu.item_at_index(1).unwrap().title().to_string(), "Settings");
        view_menu.remove_item(&full_screen);
        native.set(&view_items, sink).expect("Native::set after trailing item removed");
        assert_eq!(menu_titles(&view_menu), ["Light", "Dark", "Next Page"]);
        drop(native);
        app.set_main_menu(None);

        // The default app menu installed by `rune-window` (and an untagged default app menu)
        // translates all six items (including Services, Hide Others, and Show All) on initial
        // setup and across repeated `set_labels` switches, even when translated titles do not end
        // with the process name, while leaving custom submenus, targeted items, custom-tagged
        // items, and custom About replacements untouched.
        let set_german = || {
            rune::set_labels(|label| match label {
                rune::Label::About(app) => Some(format!("Über {app}")),
                rune::Label::Services => Some("Dienste".into()),
                rune::Label::Hide(app) => Some(format!("{app} ausblenden")),
                rune::Label::HideOthers => Some("Andere ausblenden".into()),
                rune::Label::ShowAll => Some("Alle einblenden".into()),
                rune::Label::Quit(app) => Some(format!("{app} beenden")),
                _ => None,
            });
        };
        let german_titles = [
            format!("Über {name}"),
            "".into(),
            "Dienste".into(),
            format!("{name} ausblenden"),
            "Andere ausblenden".into(),
            "Alle einblenden".into(),
            "".into(),
            format!("{name} beenden"),
        ];
        set_german();
        rune_window::platform::macos::install_default_menu();
        let root = app.main_menu().expect("default main menu");
        let app_menu = root.item_at_index(0).unwrap().submenu().unwrap();
        default_macos::add_standard_objc(&app);
        assert_eq!(menu_titles(&app_menu), german_titles);

        let extra_sub = NSMenu::new();
        let extra_top = NSMenuItem::new();
        extra_top.set_title(&NSString::from_str("Extra Submenu"));
        extra_top.set_submenu(Some(&extra_sub));
        let targeted_hide = make_item("Custom Hide", Some(sel!(hide:)), "");
        let _: () = msg_send![&targeted_hide, setTarget: app.as_ptr().cast::<AnyObject>()];
        let tagged_quit = make_item("Custom Quit", Some(sel!(terminate:)), "");
        tagged_quit.set_tag(42);
        let replaced_about = make_item("Custom About", Some(sel!(orderFrontStandardAboutPanel:)), "");
        replaced_about.set_tag(default_macos::ABOUT_REPLACEMENT);
        app_menu.add_item(&extra_top);
        app_menu.add_item(&targeted_hide);
        app_menu.add_item(&tagged_quit);
        app_menu.add_item(&replaced_about);

        rune::set_labels(|label| match label {
            rune::Label::About(app) => Some(format!("À propos de {app}")),
            rune::Label::Services => Some("Services (FR)".into()),
            rune::Label::Hide(app) => Some(format!("Masquer {app}")),
            rune::Label::HideOthers => Some("Masquer les autres".into()),
            rune::Label::ShowAll => Some("Tout afficher".into()),
            rune::Label::Quit(app) => Some(format!("Quitter {app}")),
            _ => None,
        });
        default_macos::relabel_objc(&app);
        assert_eq!(
            &menu_titles(&app_menu)[..8],
            [
                format!("À propos de {name}"),
                "".into(),
                "Services (FR)".into(),
                format!("Masquer {name}"),
                "Masquer les autres".into(),
                "Tout afficher".into(),
                "".into(),
                format!("Quitter {name}"),
            ],
        );
        assert_eq!(
            &menu_titles(&app_menu)[8..],
            ["Extra Submenu", "Custom Hide", "Custom Quit", "Custom About"],
        );

        rune::set_labels(|_| None);
        default_macos::relabel_objc(&app);
        assert_eq!(
            &menu_titles(&app_menu)[..8],
            [
                format!("About {name}"),
                "".into(),
                "Services".into(),
                format!("Hide {name}"),
                "Hide Others".into(),
                "Show All".into(),
                "".into(),
                format!("Quit {name}"),
            ],
        );

        // An untagged (tag == 0) default app menu referencing `NSApp.servicesMenu` also relabels
        // all six items without needing `APP_ITEM`.
        app.set_main_menu(None);
        first_services_item.set_submenu(None);
        let untagged_root = NSMenu::new();
        let untagged_top = NSMenuItem::new();
        let untagged_app = NSMenu::new();
        let untagged_services = make_item("Services", None, "");
        untagged_services.set_submenu(Some(&services));
        let untagged_hide_others = make_item("Hide Others", Some(sel!(hideOtherApplications:)), "h");
        untagged_hide_others.set_key_equivalent_modifier_mask(command | Flags::Option);
        for entry in [
            make_item(&format!("About {name}"), Some(sel!(orderFrontStandardAboutPanel:)), ""),
            NSMenuItem::separator_item(),
            untagged_services,
            make_item(&format!("Hide {name}"), Some(sel!(hide:)), "h"),
            untagged_hide_others,
            make_item("Show All", Some(sel!(unhideAllApplications:)), ""),
            NSMenuItem::separator_item(),
            make_item(&format!("Quit {name}"), Some(sel!(terminate:)), "q"),
        ] {
            assert_eq!(entry.tag(), 0);
            untagged_app.add_item(&entry);
        }
        untagged_top.set_submenu(Some(&untagged_app));
        untagged_root.add_item(&untagged_top);
        app.set_main_menu(Some(&untagged_root));
        set_german();
        default_macos::relabel_objc(&app);
        assert_eq!(menu_titles(&untagged_app), german_titles);

        // A deferred launch menu bar installed with no pending standard-menu request (such as a
        // windowless launch) also picks up `set_labels` immediately.
        app.set_main_menu(None);
        set_german();
        rune_shell::native_menu::guard::bar_waits_impl();
        assert!(rune_shell::native_menu::guard::bar_ready_impl());
        let root = app.main_menu().expect("bar_ready main menu");
        let app_menu = root.item_at_index(0).unwrap().submenu().unwrap();
        assert_eq!(menu_titles(&app_menu), german_titles);
        rune::set_labels(|_| None);
        app.set_main_menu(None);

        // Repeat-bypass availability check for standard `paste:` tracks visibility, enabled state
        // (including enclosing Edit menu), nil target, and yielding when a custom item claims ⌘V.
        use rune_shell::native_menu::standard_macos;
        assert!(!standard_macos::has_available_responder_item(&app, sel!(paste:)));
        let root = default_macos::ensure_objc(&app);
        default_macos::add_standard_objc(&app);
        assert!(standard_macos::has_available_responder_item(&app, sel!(paste:)));
        let edit_top = root.item_at_index(1).unwrap();
        let edit_menu = edit_top.submenu().unwrap();
        let paste_item = (0..edit_menu.number_of_items())
            .filter_map(|i| edit_menu.item_at_index(i))
            .find(|i| item_action(i) == Some(sel!(paste:)))
            .expect("standard Paste item");
        let _: () = msg_send![&edit_menu, setAutoenablesItems: rune_objc::NO];
        let _: () = msg_send![&paste_item, setEnabled: rune_objc::NO];
        assert!(!standard_macos::has_available_responder_item(&app, sel!(paste:)));
        let _: () = msg_send![&paste_item, setEnabled: rune_objc::YES];
        paste_item.set_hidden(true);
        assert!(!standard_macos::has_available_responder_item(&app, sel!(paste:)));
        paste_item.set_hidden(false);
        let _: () = msg_send![&root, setAutoenablesItems: rune_objc::NO];
        let _: () = msg_send![&edit_top, setEnabled: rune_objc::NO];
        assert!(!standard_macos::has_available_responder_item(&app, sel!(paste:)));
        let _: () = msg_send![&edit_top, setEnabled: rune_objc::YES];
        let _: () = msg_send![&paste_item, setTarget: app.as_ptr().cast::<AnyObject>()];
        assert!(!standard_macos::has_available_responder_item(&app, sel!(paste:)));
        let _: () = msg_send![&paste_item, setTarget: std::ptr::null::<AnyObject>()];
        assert!(standard_macos::has_available_responder_item(&app, sel!(paste:)));
        let custom_paste = make_item("Custom Paste", Some(sel!(runeMenuAction:)), "v");
        default_macos::adding_objc(&app, || edit_menu.add_item(&custom_paste));
        assert!(!standard_macos::has_available_responder_item(&app, sel!(paste:)));
        edit_menu.remove_item(&custom_paste);
        default_macos::sync_standard_objc(&app);
        assert!(standard_macos::has_available_responder_item(&app, sel!(paste:)));
        standard_macos::shutdown();
        app.set_main_menu(None);
    }
    println!("PASS: default titles/selectors/keys, Services, idempotence, custom and empty menus preserved; standard Edit/Window items, nil targets, Mac menu order, custom equivalents win (including ⌘Q across promote), custom About hides/restores standard About, shared menus kept, no Quit until promoted, trailing AppKit items stay after app items on set_menu, untagged default app menu follows set_labels");
}
