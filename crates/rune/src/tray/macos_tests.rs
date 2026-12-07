use super::*;
use objc2_app_kit::{NSBitmapImageRep, NSMenuItem};
use objc2_foundation::{NSPoint, NSSize};
use std::{collections::VecDeque, sync::atomic::AtomicUsize};

struct FakeStatusItem {
    image: RefCell<Option<Retained<NSImage>>>,
    titles: RefCell<Vec<String>>,
    tooltips: RefCell<Vec<Option<String>>>,
    accessibility: RefCell<Vec<(Option<String>, Option<String>)>>,
    highlights: RefCell<Vec<bool>>,
    pending_main: RefCell<VecDeque<Box<dyn FnOnce() + Send>>>,
    rect: Cell<Option<[i32; 4]>>,
    attached_menus: RefCell<Vec<Option<Retained<NSMenu>>>>,
    popped_menus: RefCell<Vec<Retained<NSMenu>>>,
    removed: Cell<bool>,
    #[allow(clippy::type_complexity)]
    on_pop_up: RefCell<Option<Box<dyn Fn(&NSMenu)>>>,
}

impl FakeStatusItem {
    fn new() -> Self {
        Self {
            image: RefCell::new(None),
            titles: RefCell::new(Vec::new()),
            tooltips: RefCell::new(Vec::new()),
            accessibility: RefCell::new(Vec::new()),
            highlights: RefCell::new(Vec::new()),
            pending_main: RefCell::new(VecDeque::new()),
            rect: Cell::new(Some([2400, 0, 56, 48])),
            attached_menus: RefCell::new(Vec::new()),
            popped_menus: RefCell::new(Vec::new()),
            removed: Cell::new(false),
            on_pop_up: RefCell::new(None),
        }
    }

    fn drain_main(&self) -> usize {
        let mut ran = 0;
        loop {
            let next = self.pending_main.borrow_mut().pop_front();
            let Some(work) = next else { break };
            work();
            ran += 1;
        }
        ran
    }
}

impl StatusItemHost for FakeStatusItem {
    fn set_image(&self, image: &NSImage) {
        *self.image.borrow_mut() = Some(Retained::from(image));
    }

    fn set_title(&self, title: &str) {
        self.titles.borrow_mut().push(title.to_owned());
    }

    fn set_tooltip(&self, tooltip: Option<&str>) {
        self.tooltips.borrow_mut().push(tooltip.map(str::to_owned));
    }

    fn set_accessibility(&self, identifier: Option<&str>, label: Option<&str>) {
        self.accessibility
            .borrow_mut()
            .push((identifier.map(str::to_owned), label.map(str::to_owned)));
    }

    fn set_highlighted(&self, highlighted: bool) {
        self.highlights.borrow_mut().push(highlighted);
    }

    fn screen_rect(&self, _mtm: MainThreadMarker) -> Option<[i32; 4]> {
        if self.removed.get() { None } else { self.rect.get() }
    }

    fn set_menu(&self, menu: Option<&NSMenu>) {
        self.attached_menus.borrow_mut().push(menu.map(Retained::from));
    }

    fn pop_up_menu(&self, menu: &NSMenu) {
        self.popped_menus.borrow_mut().push(Retained::from(menu));
        if let Some(cb) = self.on_pop_up.borrow().as_ref() {
            cb(menu);
        }
    }

    fn on_main(&self, work: Box<dyn FnOnce() + Send>) {
        self.pending_main.borrow_mut().push_back(work);
    }

    fn remove(&self) {
        self.removed.set(true);
    }
}

fn new_with_fake(
    mtm: MainThreadMarker,
    spec: TraySpec,
    thickness: f64,
    on_event: impl Fn(TrayEvent) + Send + Sync + 'static,
) -> Result<(Native, Rc<FakeStatusItem>, Retained<ButtonTarget>), TrayError> {
    let thickness = valid_thickness(thickness);
    let label = accessibility_label(&spec).to_owned();
    let image = make_image(&spec.icon, thickness, &label)?;
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let model = Arc::new(Mutex::new(Model {
        id: spec.id,
        accessibility_label: label,
        title: String::new(),
        tooltip: spec.tooltip,
        icon: spec.icon,
        thickness,
        menu: spec.menu,
        menu_on_primary_click: spec.menu_on_primary_click,
        rect: None,
        highlighted: false,
    }));
    let target = alloc_button_target(mtm, id, model.clone(), Arc::new(on_event));
    let fake = Rc::new(FakeStatusItem::new());
    let host: Rc<dyn StatusItemHost> = fake.clone();
    let native = install_native(mtm, id, model, target.clone(), host, &image);
    Ok((native, fake, target))
}

#[test]
fn make_image_sets_point_size_template_accessibility_and_premultiplied_pixels() {
    // 44x44 @2x template icon fits 22x22 pt menu bar.
    let icon = TrayIcon::rgba(44, 44, vec![255; 44 * 44 * 4]).template(true);
    let image = make_image(&icon, 22.0, "Rune Status").unwrap();
    assert_eq!(image.size(), NSSize::new(22.0, 22.0));
    assert!(image.isTemplate());
    assert_eq!(image.accessibilityDescription().map(|s| s.to_string()), Some("Rune Status".into()));
    let reps = image.representations();
    assert_eq!(reps.len(), 1);
    let rep = reps.objectAtIndex(0);
    assert_eq!(rep.pixelsWide(), 44);
    assert_eq!(rep.pixelsHigh(), 44);
    assert_eq!(rep.size(), NSSize::new(22.0, 22.0));

    // Wide 4x2 non-template icon preserves 2:1 aspect ratio -> 44x22 pt and premultiplies alpha.
    let mut pixels = vec![0u8; 4 * 2 * 4];
    // Pixel (0, 0): straight RGBA (200, 100, 50, 128) -> premultiplied (100, 50, 25, 128).
    pixels[0..4].copy_from_slice(&[200, 100, 50, 128]);
    // Pixel (1, 0): fully transparent straight RGBA (255, 255, 255, 0) -> (0, 0, 0, 0).
    pixels[4..8].copy_from_slice(&[255, 255, 255, 0]);
    let wide = TrayIcon::rgba(4, 2, pixels);
    let wide_img = make_image(&wide, 22.0, "").unwrap();
    assert_eq!(wide_img.size(), NSSize::new(44.0, 22.0));
    assert!(!wide_img.isTemplate());
    assert!(wide_img.accessibilityDescription().is_none());
    let rep = wide_img.representations().objectAtIndex(0);
    let bitmap = rep.downcast::<NSBitmapImageRep>().expect("NSBitmapImageRep");
    // SAFETY: bitmap owns 4x2x4 bytes with stride >= 16.
    let first_row = unsafe { std::slice::from_raw_parts(bitmap.bitmapData(), 8) };
    assert_eq!(&first_row[0..4], &[100, 50, 25, 128]);
    assert_eq!(&first_row[4..8], &[0, 0, 0, 0]);
}

#[test]
fn make_image_attaches_multiple_scale_representations_and_honors_point_size() {
    // 1x (22x22) + 2x (44x44) at default bar thickness (22 pt).
    let mut px_1x = vec![0u8; 22 * 22 * 4];
    px_1x[0..4].copy_from_slice(&[200, 100, 50, 128]);
    let mut px_2x = vec![0u8; 44 * 44 * 4];
    px_2x[0..4].copy_from_slice(&[100, 200, 50, 255]);
    let multi = TrayIcon::rgba(22, 22, px_1x).with_rgba(44, 44, px_2x).template(true);
    let image = make_image(&multi, 22.0, "Multi").unwrap();
    assert_eq!(image.size(), NSSize::new(22.0, 22.0));
    assert!(image.isTemplate());
    let reps = image.representations();
    assert_eq!(reps.len(), 2);

    let rep_1x = reps.objectAtIndex(0);
    assert_eq!(rep_1x.pixelsWide(), 22);
    assert_eq!(rep_1x.pixelsHigh(), 22);
    assert_eq!(rep_1x.size(), NSSize::new(22.0, 22.0));
    let bmp_1x = rep_1x.downcast::<NSBitmapImageRep>().expect("NSBitmapImageRep");
    // SAFETY: bitmap owns 22x22x4 bytes.
    let p0_1x = unsafe { std::slice::from_raw_parts(bmp_1x.bitmapData(), 4) };
    assert_eq!(p0_1x, &[100, 50, 25, 128]);

    let rep_2x = reps.objectAtIndex(1);
    assert_eq!(rep_2x.pixelsWide(), 44);
    assert_eq!(rep_2x.pixelsHigh(), 44);
    assert_eq!(rep_2x.size(), NSSize::new(22.0, 22.0));
    let bmp_2x = rep_2x.downcast::<NSBitmapImageRep>().expect("NSBitmapImageRep");
    // SAFETY: bitmap owns 44x44x4 bytes.
    let p0_2x = unsafe { std::slice::from_raw_parts(bmp_2x.bitmapData(), 4) };
    assert_eq!(p0_2x, &[100, 200, 50, 255]);

    // Explicit 18x18 pt logical size with 18x18 (1x) + 36x36 (2x) bitmaps inside a 22 pt bar.
    let compact = TrayIcon::rgba(18, 18, vec![255; 18 * 18 * 4])
        .with_rgba(36, 36, vec![255; 36 * 36 * 4])
        .point_size(18.0, 18.0)
        .template(true);
    let compact_img = make_image(&compact, 22.0, "Compact").unwrap();
    assert_eq!(compact_img.size(), NSSize::new(18.0, 18.0));
    let compact_reps = compact_img.representations();
    assert_eq!(compact_reps.len(), 2);
    assert_eq!(compact_reps.objectAtIndex(0).pixelsWide(), 18);
    assert_eq!(compact_reps.objectAtIndex(0).pixelsHigh(), 18);
    assert_eq!(compact_reps.objectAtIndex(0).size(), NSSize::new(18.0, 18.0));
    assert_eq!(compact_reps.objectAtIndex(1).pixelsWide(), 36);
    assert_eq!(compact_reps.objectAtIndex(1).pixelsHigh(), 36);
    assert_eq!(compact_reps.objectAtIndex(1).size(), NSSize::new(18.0, 18.0));
}

#[test]
fn make_image_refuses_zero_or_mismatched_dimensions() {
    for (w, h, len) in [(0, 0, 0), (0, 16, 0), (16, 0, 0), (2, 2, 12)] {
        let icon = TrayIcon::rgba(w, h, vec![0; len]);
        assert!(matches!(make_image(&icon, 22.0, "T"), Err(TrayError::Backend(_))));
    }
    let bad_extra_zero = TrayIcon::rgba(22, 22, vec![255; 22 * 22 * 4]).with_rgba(0, 44, Vec::new());
    assert!(matches!(make_image(&bad_extra_zero, 22.0, "T"), Err(TrayError::Backend(_))));
    let bad_extra_len = TrayIcon::rgba(22, 22, vec![255; 22 * 22 * 4]).with_rgba(44, 44, vec![0; 8]);
    assert!(matches!(make_image(&bad_extra_len, 22.0, "T"), Err(TrayError::Backend(_))));
    let bad_pt = TrayIcon::rgba(18, 18, vec![255; 18 * 18 * 4]).point_size(0.0, 18.0);
    assert!(matches!(make_image(&bad_pt, 22.0, "T"), Err(TrayError::Backend(_))));
}

#[test]
fn tray_new_off_main_thread_returns_backend_error() {
    let result = std::thread::spawn(|| {
        let spec = TraySpec::new("id", "Title", TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]));
        super::super::Tray::new(spec, |_| {})
    })
    .join()
    .unwrap();
    assert!(matches!(result, Err(TrayError::Backend(_))));
}

#[test]
fn event_action_classifies_synthetic_nsevent_clicks() {
    let mk = |ty, flags| {
        NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            ty,
            NSPoint::new(0.0, 0.0),
            flags,
            0.0,
            0,
            None,
            0,
            1,
            1.0,
        )
        .unwrap()
    };
    assert_eq!(event_action(None), MacClickAction::Activate);
    assert_eq!(event_action(Some(&mk(NSEventType::LeftMouseUp, NSEventModifierFlags::empty()))), MacClickAction::Activate);
    assert_eq!(event_action(Some(&mk(NSEventType::RightMouseUp, NSEventModifierFlags::empty()))), MacClickAction::ShowMenu);
    assert_eq!(event_action(Some(&mk(NSEventType::LeftMouseUp, NSEventModifierFlags::Control))), MacClickAction::ShowMenu);
}

#[test]
fn fake_host_lifecycle_menu_tooltip_clicks_and_drop() { crate::testing::on_main(); }

/// AppKit requires the main thread; `on_main` runs this body on it.
fn fake_host_lifecycle_menu_tooltip_clicks_and_drop_on_main(mtm: MainThreadMarker) {
    let events: Arc<Mutex<Vec<TrayEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let spec = TraySpec::new("dev.rune.test", "Test Tray", TrayIcon::rgba(32, 32, vec![255; 32 * 32 * 4]).template(true))
        .tooltip("Initial tip")
        .menu(vec![
            TrayItem::action("open", "Open"),
            TrayItem::Separator,
            TrayItem::action("disabled", "Disabled").enabled(false),
            TrayItem::action("quit", "Quit"),
        ]);

    let (native, fake, target) = new_with_fake(mtm, spec, 22.0, move |ev| {
        sink.lock().unwrap().push(ev);
    })
    .unwrap();

    // Image, initial accessibility metadata, and initial tooltip applied; no attached menu.
    let img = fake.image.borrow().clone().expect("image set");
    assert_eq!(img.size(), NSSize::new(22.0, 22.0));
    assert!(img.isTemplate());
    assert_eq!(img.accessibilityDescription().map(|s| s.to_string()), Some("Test Tray".into()));
    assert_eq!(
        *fake.accessibility.borrow(),
        vec![(Some("dev.rune.test".into()), Some("Test Tray".into()))]
    );
    assert!(fake.attached_menus.borrow().is_empty(), "default tray attaches no menu");
    assert_eq!(*fake.tooltips.borrow(), vec![Some("Initial tip".into())]);

    // Tooltip updates including clearing to empty -> None.
    native.set_tooltip("Updated tip".into());
    native.set_tooltip(String::new());
    assert_eq!(
        *fake.tooltips.borrow(),
        vec![Some("Initial tip".into()), Some("Updated tip".into()), None]
    );

    // Primary click sends Activate { token: None }.
    target.handle_click(mtm, MacClickAction::Activate);
    assert_eq!(*events.lock().unwrap(), vec![TrayEvent::Activate { token: None }]);

    // Secondary click builds and pops the flat NSMenu.
    target.handle_click(mtm, MacClickAction::ShowMenu);
    assert_eq!(fake.popped_menus.borrow().len(), 1);
    let menu = fake.popped_menus.borrow()[0].clone();
    assert!(!menu.autoenablesItems());
    assert_eq!(menu.numberOfItems(), 4);
    let open = menu.itemAtIndex(0).unwrap();
    let sep = menu.itemAtIndex(1).unwrap();
    let disabled = menu.itemAtIndex(2).unwrap();
    let quit = menu.itemAtIndex(3).unwrap();
    assert_eq!(open.title().to_string(), "Open");
    assert!(open.isEnabled());
    assert!(sep.isSeparatorItem());
    assert_eq!(disabled.title().to_string(), "Disabled");
    assert!(!disabled.isEnabled());
    assert_eq!(quit.title().to_string(), "Quit");
    assert!(quit.isEnabled());

    // Invoking action on enabled items fires Menu(id); disabled item does not.
    // SAFETY: invoking the ObjC target/action installed on the main-thread test menu items.
    unsafe {
        let open_target = open.target().unwrap();
        let _: () = msg_send![&*open_target, runeTrayMenuPick: &*open];
        let disabled_target = disabled.target().unwrap();
        let _: () = msg_send![&*disabled_target, runeTrayMenuPick: &*disabled];
        let quit_target = quit.target().unwrap();
        let _: () = msg_send![&*quit_target, runeTrayMenuPick: &*quit];
    }
    assert_eq!(
        *events.lock().unwrap(),
        vec![
            TrayEvent::Activate { token: None },
            TrayEvent::MenuOpened,
            TrayEvent::Menu("open".into()),
            TrayEvent::Menu("quit".into()),
        ]
    );

    // Updating the menu changes subsequent pop-ups and clears old menu targets.
    native.set_menu(vec![TrayItem::action("resume", "Resume")]);
    target.handle_click(mtm, MacClickAction::ShowMenu);
    assert_eq!(fake.popped_menus.borrow().len(), 2);
    assert!(open.target().is_none(), "previous menu targets cleared on replacement");
    let new_menu = fake.popped_menus.borrow()[1].clone();
    assert_eq!(new_menu.numberOfItems(), 1);
    assert_eq!(new_menu.itemAtIndex(0).unwrap().title().to_string(), "Resume");

    // Empty menu does not pop up.
    native.set_menu(Vec::new());
    target.handle_click(mtm, MacClickAction::ShowMenu);
    assert_eq!(fake.popped_menus.borrow().len(), 2);

    // Drop removes the status item and clears the latest menu's targets.
    assert!(!fake.removed.get());
    drop(native);
    assert!(fake.removed.get());
    assert!(new_menu.itemAtIndex(0).unwrap().target().is_none());
}

#[test]
fn callback_panic_is_caught_and_reentrant_menu_click_is_ignored() { crate::testing::on_main(); }

fn callback_panic_is_caught_and_reentrant_menu_click_is_ignored_on_main(mtm: MainThreadMarker) {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let spec = TraySpec::new("dev.rune.panic", "Panic", TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]))
        .menu(vec![TrayItem::action("a", "A")]);
    let (native, fake, target) = new_with_fake(mtm, spec, 22.0, move |_| {
        count.fetch_add(1, Ordering::SeqCst);
        panic!("boom");
    })
    .unwrap();

    // Panicking Activate callback does not unwind.
    target.handle_click(mtm, MacClickAction::Activate);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Re-entrant click while pop_up_menu is active is ignored.
    let target_for_cb = target.clone();
    *fake.on_pop_up.borrow_mut() = Some(Box::new(move |_| {
        target_for_cb.handle_click(mtm, MacClickAction::ShowMenu);
    }));
    target.handle_click(mtm, MacClickAction::ShowMenu);
    assert_eq!(fake.popped_menus.borrow().len(), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    drop(native);
}

#[test]
fn fake_host_set_icon_set_title_rect_and_check_menu_items() { crate::testing::on_main(); }

fn fake_host_set_icon_set_title_rect_and_check_menu_items_on_main(mtm: MainThreadMarker) {
    let events: Arc<Mutex<Vec<TrayEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let spec = TraySpec::new(
        "dev.rune.live",
        "Live Status",
        TrayIcon::rgba(32, 32, vec![255; 32 * 32 * 4]).template(true),
    )
    .menu(vec![
        TrayItem::action("open", "Open"),
        TrayItem::check("hud", "Show HUD", false),
        TrayItem::check("alert", "Alert", true),
        TrayItem::check("locked", "Locked", true).enabled(false),
    ]);

    let (native, fake, target) = new_with_fake(mtm, spec, 22.0, move |ev| {
        sink.lock().unwrap().push(ev);
    })
    .unwrap();

    // Initial rect comes from host; live updates reflect immediately on main thread.
    assert_eq!(native.rect(), Some([2400, 0, 56, 48]));
    fake.rect.set(Some([2320, 0, 92, 48]));
    assert_eq!(native.rect(), Some([2320, 0, 92, 48]));

    // set_title updates host and supports clearing back to empty.
    assert!(fake.titles.borrow().is_empty(), "Tray::new keeps title text unset");
    native.set_title("42%".into());
    native.set_title(String::new());
    assert_eq!(*fake.titles.borrow(), vec!["42%".to_owned(), String::new()]);

    // set_icon_name is a clean no-op on macOS.
    native.set_icon_name("ignored-symbolic".into());

    // set_icon swaps the NSImage (updating size/template while preserving accessibility label).
    let wide_alert = TrayIcon::rgba(48, 24, [255, 64, 64, 255].repeat(48 * 24));
    native.set_icon(wide_alert).unwrap();
    let img = fake.image.borrow().clone().expect("updated image");
    assert_eq!(img.size(), NSSize::new(44.0, 22.0));
    assert!(!img.isTemplate());
    assert_eq!(img.accessibilityDescription().map(|s| s.to_string()), Some("Live Status".into()));

    // Invalid icons are rejected without replacing the current NSImage.
    assert!(matches!(native.set_icon(TrayIcon::rgba(0, 16, Vec::new())), Err(TrayError::Backend(_))));
    assert!(matches!(native.set_icon(TrayIcon::rgba(4, 4, vec![0; 8])), Err(TrayError::Backend(_))));
    assert_eq!(fake.image.borrow().as_ref().unwrap().size(), NSSize::new(44.0, 22.0));

    // Check menu items set NSMenuItem.state (1 = on, 0 = off) and dispatch enabled clicks.
    target.handle_click(mtm, MacClickAction::ShowMenu);
    let menu = fake.popped_menus.borrow()[0].clone();
    assert_eq!(menu.numberOfItems(), 4);
    let open = menu.itemAtIndex(0).unwrap();
    let hud = menu.itemAtIndex(1).unwrap();
    let alert = menu.itemAtIndex(2).unwrap();
    let locked = menu.itemAtIndex(3).unwrap();
    assert_eq!(open.state(), 0);
    assert_eq!(hud.state(), 0);
    assert!(hud.isEnabled());
    assert_eq!(alert.state(), 1);
    assert!(alert.isEnabled());
    assert_eq!(locked.state(), 1);
    assert!(!locked.isEnabled());

    // SAFETY: invoking target/action installed on the main-thread test menu items.
    unsafe {
        let hud_target = hud.target().unwrap();
        let _: () = msg_send![&*hud_target, runeTrayMenuPick: &*hud];
        let locked_target = locked.target().unwrap();
        let _: () = msg_send![&*locked_target, runeTrayMenuPick: &*locked];
    }
    assert_eq!(*events.lock().unwrap(), vec![TrayEvent::MenuOpened, TrayEvent::Menu("hud".into())]);

    // Flipping checked state via set_menu updates subsequent pop-ups.
    native.set_menu(vec![TrayItem::check("hud", "Show HUD", true)]);
    target.handle_click(mtm, MacClickAction::ShowMenu);
    let next_menu = fake.popped_menus.borrow()[1].clone();
    assert_eq!(next_menu.itemAtIndex(0).unwrap().state(), 1);

    // Reading rect off the main thread returns the cached reading without blocking.
    let native = Arc::new(native);
    let for_thread = native.clone();
    let off_main_rect = std::thread::spawn(move || for_thread.rect()).join().unwrap();
    assert_eq!(off_main_rect, Some([2320, 0, 92, 48]));

    // Removing all tray items on exit hides the status item immediately before Drop runs.
    remove_all_on_main();
    assert!(fake.removed.get(), "remove_all must remove live status items immediately");
    assert_eq!(native.rect(), None);

    drop(native);
}

#[test]
fn set_highlighted_survives_icon_title_and_menu_updates() { crate::testing::on_main(); }

fn set_highlighted_survives_icon_title_and_menu_updates_on_main(mtm: MainThreadMarker) {
    let spec = TraySpec::new("dev.rune.pill", "Pill", TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]))
        .menu(vec![TrayItem::action("a", "A")]);
    let (native, fake, target) = new_with_fake(mtm, spec, 22.0, |_| {}).unwrap();

    // Not highlighted: live updates and clicks leave the button alone and queue no reapply.
    native.set_title("1".into());
    native.set_icon(TrayIcon::rgba(16, 16, vec![0; 16 * 16 * 4])).unwrap();
    target.handle_click(mtm, MacClickAction::Activate);
    target.handle_click(mtm, MacClickAction::ShowMenu);
    assert_eq!(fake.popped_menus.borrow().len(), 1);
    assert_eq!(fake.drain_main(), 0);
    assert!(fake.highlights.borrow().is_empty());

    // Highlighted: immediate apply plus queued follow-up on the main queue, and synchronous
    // reapply across title and icon changes.
    native.set_highlighted(true);
    assert_eq!(*fake.highlights.borrow(), vec![true]);
    assert_eq!(fake.drain_main(), 1);
    assert_eq!(*fake.highlights.borrow(), vec![true, true]);

    fake.highlights.borrow_mut().clear();
    native.set_title("2".into());
    native.set_icon(TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4])).unwrap();
    assert_eq!(*fake.highlights.borrow(), vec![true, true]);

    // Non-empty context menu click queues reapply_highlight on the main queue after pop_up_menu.
    fake.highlights.borrow_mut().clear();
    target.handle_click(mtm, MacClickAction::ShowMenu);
    assert_eq!(fake.popped_menus.borrow().len(), 2);
    assert!(fake.highlights.borrow().is_empty());
    assert_eq!(fake.drain_main(), 1);
    assert_eq!(*fake.highlights.borrow(), vec![true]);

    // Empty-menu right-click / Control-click skips pop_up_menu but still queues reapply_highlight.
    native.set_menu(Vec::new());
    fake.highlights.borrow_mut().clear();
    target.handle_click(mtm, MacClickAction::ShowMenu);
    assert_eq!(fake.popped_menus.borrow().len(), 2);
    assert!(fake.highlights.borrow().is_empty());
    assert_eq!(fake.drain_main(), 1);
    assert_eq!(*fake.highlights.borrow(), vec![true]);

    // Activate click when the app keeps its popover open without calling set_highlighted again
    // also queues reapply_highlight on the main queue.
    fake.highlights.borrow_mut().clear();
    target.handle_click(mtm, MacClickAction::Activate);
    assert!(fake.highlights.borrow().is_empty());
    assert_eq!(fake.drain_main(), 1);
    assert_eq!(*fake.highlights.borrow(), vec![true]);

    // Clearing the highlight before the queued click reapply runs prevents a stale true reapply.
    fake.highlights.borrow_mut().clear();
    target.handle_click(mtm, MacClickAction::Activate);
    native.set_highlighted(false);
    assert_eq!(*fake.highlights.borrow(), vec![false]);
    assert_eq!(fake.drain_main(), 2);
    assert_eq!(*fake.highlights.borrow(), vec![false, false]);

    // Once unhighlighted, further updates and clicks leave the button alone.
    fake.highlights.borrow_mut().clear();
    native.set_title("3".into());
    target.handle_click(mtm, MacClickAction::Activate);
    target.handle_click(mtm, MacClickAction::ShowMenu);
    assert_eq!(fake.drain_main(), 0);
    assert!(fake.highlights.borrow().is_empty());
    drop(native);
}

/// A main-thread value a tray callback reads; callbacks must be `Send + Sync`.
struct OnMain<T>(T);
// SAFETY: these tests create, read and drop it only on the main thread.
unsafe impl<T> Send for OnMain<T> {}
// SAFETY: as above.
unsafe impl<T> Sync for OnMain<T> {}

type Slot<T> = Arc<Mutex<Option<T>>>;

/// A callback that drops the tray when `matches` returns true, then records whether the object
/// `watch` points at is alive.
fn drop_tray_then_check<T: Message + 'static>(
    tray: &Slot<Native>,
    watch: &Slot<OnMain<objc2::rc::Weak<T>>>,
    seen: &Arc<Mutex<Vec<bool>>>,
    matches: impl Fn(&TrayEvent) -> bool + Send + Sync + 'static,
) -> impl Fn(TrayEvent) + Send + Sync + 'static {
    let (tray, watch, seen) = (tray.clone(), watch.clone(), seen.clone());
    move |event| {
        if !matches(&event) {
            return;
        }
        // Copied out first: the closure itself is freed with its target when the bug fires.
        let (tray, watch, seen) = (tray.clone(), watch.clone(), seen.clone());
        let native = tray.lock().unwrap().take();
        let id = native.as_ref().map(|n| n.id);
        drop(native);
        // Off the main thread `Drop` leaves the removal to the main queue; do it now, as on it.
        if let Some(id) = id {
            remove_item(id);
        }
        let alive = watch.lock().unwrap().as_ref().is_some_and(|w| w.0.load().is_some());
        seen.lock().unwrap().push(alive);
    }
}

#[test]
fn tray_dropped_in_its_activate_callback_keeps_the_button_target_until_the_click_returns() { crate::testing::on_main(); }

fn tray_dropped_in_its_activate_callback_keeps_the_button_target_until_the_click_returns_on_main(mtm: MainThreadMarker) {
    let (tray, watch, seen): (Slot<Native>, Slot<_>, Arc<Mutex<Vec<bool>>>) = Default::default();
    let spec = TraySpec::new("dev.rune.drop-activate", "Drop", TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]));
    let on_event = drop_tray_then_check::<ButtonTarget>(&tray, &watch, &seen, |e| matches!(e, TrayEvent::Activate { .. }));
    let (native, fake, target) = new_with_fake(mtm, spec, 22.0, on_event).unwrap();
    *watch.lock().unwrap() = Some(OnMain(objc2::rc::Weak::from_retained(&target)));
    *tray.lock().unwrap() = Some(native);
    // Only `ITEMS` owns the target now, as with AppKit's non-retaining button target.
    let raw = Retained::as_ptr(&target);
    drop(target);
    // SAFETY: `ITEMS` keeps the target alive at least until the callback drops the tray.
    unsafe { (*raw).handle_click(mtm, MacClickAction::Activate) };
    assert_eq!(*seen.lock().unwrap(), [true], "the target outlives the callback that dropped the tray");
    assert!(fake.removed.get());
    let freed = watch.lock().unwrap().take().is_some_and(|w| w.0.load().is_none());
    assert!(freed, "the target is released once the click returns");
}

#[test]
fn tray_dropped_in_its_menu_callback_keeps_the_menu_target_until_the_pick_returns() { crate::testing::on_main(); }

fn tray_dropped_in_its_menu_callback_keeps_the_menu_target_until_the_pick_returns_on_main(mtm: MainThreadMarker) {
    let (tray, watch, seen): (Slot<Native>, Slot<_>, Arc<Mutex<Vec<bool>>>) = Default::default();
    let spec = TraySpec::new("dev.rune.drop-menu", "Drop", TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]))
        .menu(vec![TrayItem::action("a", "A")]);
    let on_event = drop_tray_then_check::<MenuTarget>(&tray, &watch, &seen, |e| matches!(e, TrayEvent::Menu(_)));
    let (native, fake, target) = new_with_fake(mtm, spec, 22.0, on_event).unwrap();
    *tray.lock().unwrap() = Some(native);
    let watch_menu = watch.clone();
    *fake.on_pop_up.borrow_mut() = Some(Box::new(move |menu: &NSMenu| {
        let item = menu.itemAtIndex(0).unwrap();
        // In a pool of its own, so the getter's autoreleased reference goes with it.
        let raw = objc2::rc::autoreleasepool(|_| {
            // SAFETY: the item's target is the `MenuTarget` `build_menu` installed.
            let held: Retained<MenuTarget> = unsafe { Retained::cast_unchecked(item.target().unwrap()) };
            *watch_menu.lock().unwrap() = Some(OnMain(objc2::rc::Weak::from_retained(&held)));
            Retained::as_ptr(&held)
        });
        // Only `last_menu` owns the menu target now, as while AppKit tracks the menu.
        // SAFETY: `last_menu` keeps the target alive at least until the callback drops the tray.
        unsafe { let _: () = msg_send![&*raw, runeTrayMenuPick: &*item]; }
    }));
    target.handle_click(mtm, MacClickAction::ShowMenu);
    assert_eq!(*seen.lock().unwrap(), [true], "the menu target outlives the callback that dropped the tray");
    assert!(fake.removed.get());
    let freed = watch.lock().unwrap().take().is_some_and(|w| w.0.load().is_none());
    assert!(freed, "the menu target is released once the pick returns");
    assert!(target.ivars().last_menu.borrow().is_none());
}

#[test]
fn menu_on_primary_click_attaches_refills_detaches_and_reapplies_highlight() {
    crate::testing::on_main();
}

fn menu_on_primary_click_attaches_refills_detaches_and_reapplies_highlight_on_main(
    mtm: MainThreadMarker,
) {
    let events: Arc<Mutex<Vec<TrayEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let spec = TraySpec::new("dev.rune.menu", "Menu Tray", TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]))
        .menu_on_primary_click(true)
        .menu(vec![
            TrayItem::action("status", "Status: OK").enabled(false),
            TrayItem::Separator,
            TrayItem::action("quit", "Quit"),
        ]);

    let (native, fake, target) = new_with_fake(mtm, spec, 22.0, move |ev| {
        sink.lock().unwrap().push(ev);
    })
    .unwrap();

    // Attached menu is installed immediately with target as NSMenuDelegate.
    assert_eq!(fake.attached_menus.borrow().len(), 1);
    let menu = fake.attached_menus.borrow()[0].clone().expect("attached menu");
    assert!(menu.delegate().is_some());

    // Updating items keeps the attached menu; menuNeedsUpdate: refills from latest items.
    native.set_menu(vec![
        TrayItem::action("open", "Open"),
        TrayItem::action("disabled", "Disabled").enabled(false),
        TrayItem::check("mute", "Mute", true),
    ]);
    assert_eq!(fake.attached_menus.borrow().len(), 1);
    // SAFETY: invoking NSMenuDelegate selector on main-thread test target.
    unsafe { let _: () = msg_send![&*target, menuNeedsUpdate: &*menu]; }
    assert_eq!(menu.numberOfItems(), 3);
    let open = menu.itemAtIndex(0).unwrap();
    let disabled = menu.itemAtIndex(1).unwrap();
    let mute = menu.itemAtIndex(2).unwrap();
    assert_eq!(open.title().to_string(), "Open");
    assert_eq!(mute.state(), 1);

    // Picking an enabled item fires TrayEvent::Menu; disabled does not.
    // SAFETY: invoking target/action installed on the main-thread test menu items.
    unsafe {
        let open_target = open.target().unwrap();
        let _: () = msg_send![&*open_target, runeTrayMenuPick: &*open];
        let disabled_target = disabled.target().unwrap();
        let _: () = msg_send![&*disabled_target, runeTrayMenuPick: &*disabled];
        let mute_target = mute.target().unwrap();
        let _: () = msg_send![&*mute_target, runeTrayMenuPick: &*mute];
    }
    assert_eq!(
        *events.lock().unwrap(),
        vec![TrayEvent::MenuOpened, TrayEvent::Menu("open".into()), TrayEvent::Menu("mute".into())]
    );

    // menuDidClose: does nothing when not highlighted, and reapplies when highlighted.
    // SAFETY: invoking NSMenuDelegate selector on main-thread test target.
    unsafe { let _: () = msg_send![&*target, menuDidClose: &*menu]; }
    assert_eq!(fake.drain_main(), 0);

    native.set_highlighted(true);
    assert_eq!(fake.drain_main(), 1);
    fake.highlights.borrow_mut().clear();
    // SAFETY: invoking NSMenuDelegate selector on main-thread test target.
    unsafe { let _: () = msg_send![&*target, menuDidClose: &*menu]; }
    assert!(fake.highlights.borrow().is_empty());
    assert_eq!(fake.drain_main(), 1);
    assert_eq!(*fake.highlights.borrow(), vec![true]);

    // Clearing the menu detaches it, clears delegate & old item targets, and restores Activate.
    native.set_menu(Vec::new());
    assert_eq!(fake.attached_menus.borrow().len(), 2);
    assert!(fake.attached_menus.borrow()[1].is_none());
    assert!(menu.delegate().is_none());
    assert!(open.target().is_none());

    target.handle_click(mtm, MacClickAction::Activate);
    assert_eq!(events.lock().unwrap().last(), Some(&TrayEvent::Activate { token: None }));

    // Restoring items reattaches a menu; Drop clears its delegate and item targets.
    native.set_menu(vec![TrayItem::action("again", "Again")]);
    assert_eq!(fake.attached_menus.borrow().len(), 3);
    let reattached = fake.attached_menus.borrow()[2].clone().expect("reattached menu");
    // SAFETY: invoking NSMenuDelegate selector on main-thread test target.
    unsafe { let _: () = msg_send![&*target, menuNeedsUpdate: &*reattached]; }
    let again = reattached.itemAtIndex(0).unwrap();
    assert!(again.target().is_some());
    drop(native);
    assert!(fake.removed.get());
    assert!(reattached.delegate().is_none());
    assert!(again.target().is_none());
}

#[test]
fn set_accessibility_label_updates_host_with_spec_id_and_subsequent_icons() {
    crate::testing::on_main();
}

fn set_accessibility_label_updates_host_with_spec_id_and_subsequent_icons_on_main(
    mtm: MainThreadMarker,
) {
    let spec = TraySpec::new("dev.rune.a11y", "Initial", TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]));
    let (native, fake, _) = new_with_fake(mtm, spec, 22.0, |_| {}).unwrap();
    assert_eq!(
        *fake.accessibility.borrow(),
        vec![(Some("dev.rune.a11y".into()), Some("Initial".into()))]
    );

    native.set_accessibility_label("Agent unavailable".into());
    assert_eq!(
        *fake.accessibility.borrow(),
        vec![
            (Some("dev.rune.a11y".into()), Some("Initial".into())),
            (Some("dev.rune.a11y".into()), Some("Agent unavailable".into())),
        ]
    );
    native.set_icon(TrayIcon::rgba(16, 16, vec![128; 16 * 16 * 4])).unwrap();
    assert_eq!(
        fake.image.borrow().as_ref().unwrap().accessibilityDescription().map(|s| s.to_string()),
        Some("Agent unavailable".into())
    );

    // Clearing to empty passes None to the host and omits image accessibilityDescription.
    native.set_accessibility_label(String::new());
    assert_eq!(
        fake.accessibility.borrow().last(),
        Some(&(Some("dev.rune.a11y".into()), None))
    );
    native.set_icon(TrayIcon::rgba(16, 16, vec![64; 16 * 16 * 4])).unwrap();
    assert!(fake.image.borrow().as_ref().unwrap().accessibilityDescription().is_none());
    drop(native);
}

#[test]
fn tray_dropped_in_attached_menu_callback_keeps_menu_target_until_pick_returns() {
    crate::testing::on_main();
}

fn tray_dropped_in_attached_menu_callback_keeps_menu_target_until_pick_returns_on_main(
    mtm: MainThreadMarker,
) {
    let (tray, watch, seen): (Slot<Native>, Slot<_>, Arc<Mutex<Vec<bool>>>) = Default::default();
    let spec = TraySpec::new("dev.rune.drop-attached", "Drop", TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]))
        .menu_on_primary_click(true)
        .menu(vec![TrayItem::action("a", "A")]);
    let on_event = drop_tray_then_check::<MenuTarget>(&tray, &watch, &seen, |e| matches!(e, TrayEvent::Menu(_)));
    let (native, fake, target) = new_with_fake(mtm, spec, 22.0, on_event).unwrap();
    let menu = fake.attached_menus.borrow()[0].clone().expect("attached menu");
    // SAFETY: invoking NSMenuDelegate selector on main-thread test target.
    unsafe { let _: () = msg_send![&*target, menuNeedsUpdate: &*menu]; }
    *tray.lock().unwrap() = Some(native);
    let item = menu.itemAtIndex(0).unwrap();
    let raw = objc2::rc::autoreleasepool(|_| {
        // SAFETY: the item's target is the `MenuTarget` `populate_menu` installed.
        let held: Retained<MenuTarget> = unsafe { Retained::cast_unchecked(item.target().unwrap()) };
        *watch.lock().unwrap() = Some(OnMain(objc2::rc::Weak::from_retained(&held)));
        Retained::as_ptr(&held)
    });
    // SAFETY: `attached_menu` keeps the target alive until the callback drops the tray.
    unsafe { let _: () = msg_send![&*raw, runeTrayMenuPick: &*item]; }
    assert_eq!(*seen.lock().unwrap(), [true], "menu target outlives the callback that dropped the tray");
    assert!(fake.removed.get());
    let freed = watch.lock().unwrap().take().is_some_and(|w| w.0.load().is_none());
    assert!(freed, "menu target is released once the pick returns");
    assert!(menu.delegate().is_none());
    assert!(target.ivars().attached_menu.borrow().is_none());
}

#[test]
fn menu_opened_refreshes_popup_and_attached_menus_before_display() { crate::testing::on_main(); }

fn menu_opened_refreshes_popup_and_attached_menus_before_display_on_main(mtm: MainThreadMarker) {
    let tray_slot: Slot<Native> = Default::default();
    let events: Arc<Mutex<Vec<TrayEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let phase = Arc::new(AtomicUsize::new(0));
    let (cb_tray, cb_events, cb_phase) = (tray_slot.clone(), events.clone(), phase.clone());
    let spec = TraySpec::new("dev.rune.lazy", "Lazy", TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]));
    let (native, fake, target) = new_with_fake(mtm, spec, 22.0, move |ev| {
        cb_events.lock().unwrap().push(ev.clone());
        if ev == TrayEvent::MenuOpened
            && let Some(native) = cb_tray.lock().unwrap().as_ref()
        {
            let next = match cb_phase.fetch_add(1, Ordering::SeqCst) {
                0 => vec![TrayItem::action("fresh", "Fresh")],
                1 => vec![TrayItem::check("sync", "Synced", true)],
                _ => Vec::new(),
            };
            native.set_menu(next);
        }
    })
    .unwrap();
    *tray_slot.lock().unwrap() = Some(native);

    // Pop-up path: starts empty -> lazily populated -> refreshed -> cleared skips pop-up.
    target.handle_click(mtm, MacClickAction::ShowMenu);
    assert_eq!(fake.popped_menus.borrow().len(), 1);
    assert_eq!(fake.popped_menus.borrow()[0].itemAtIndex(0).unwrap().title().to_string(), "Fresh");

    target.handle_click(mtm, MacClickAction::ShowMenu);
    assert_eq!(fake.popped_menus.borrow().len(), 2);
    let synced = fake.popped_menus.borrow()[1].itemAtIndex(0).unwrap();
    assert_eq!(synced.title().to_string(), "Synced");
    assert_eq!(synced.state(), 1);

    target.handle_click(mtm, MacClickAction::ShowMenu);
    assert_eq!(fake.popped_menus.borrow().len(), 2);
    assert_eq!(*events.lock().unwrap(), vec![TrayEvent::MenuOpened; 3]);
    let native = tray_slot.lock().unwrap().take();
    drop(native);

    // Attached menu path (menu_on_primary_click): menuNeedsUpdate: emits MenuOpened, refills
    // with updated items, and clears items + detaches if the callback empties the menu.
    let att_slot: Slot<Native> = Default::default();
    let att_phase = Arc::new(AtomicUsize::new(0));
    let (cb_att, cb_att_phase) = (att_slot.clone(), att_phase.clone());
    let att_spec = TraySpec::new("dev.rune.lazy-att", "Lazy", TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]))
        .menu_on_primary_click(true)
        .menu(vec![TrayItem::action("stale", "Stale")]);
    let (att_native, att_fake, att_target) = new_with_fake(mtm, att_spec, 22.0, move |ev| {
        if ev == TrayEvent::MenuOpened
            && let Some(native) = cb_att.lock().unwrap().as_ref()
        {
            let next = if cb_att_phase.fetch_add(1, Ordering::SeqCst) == 0 {
                vec![TrayItem::action("live", "Live")]
            } else {
                Vec::new()
            };
            native.set_menu(next);
        }
    })
    .unwrap();
    let menu = att_fake.attached_menus.borrow()[0].clone().expect("attached menu");
    *att_slot.lock().unwrap() = Some(att_native);
    // SAFETY: invoking NSMenuDelegate selector on main-thread test target.
    unsafe { let _: () = msg_send![&*att_target, menuNeedsUpdate: &*menu]; }
    assert_eq!(menu.numberOfItems(), 1);
    assert_eq!(menu.itemAtIndex(0).unwrap().title().to_string(), "Live");
    // SAFETY: invoking NSMenuDelegate selector on main-thread test target.
    unsafe { let _: () = msg_send![&*att_target, menuNeedsUpdate: &*menu]; }
    assert_eq!(menu.numberOfItems(), 0);
    assert!(menu.delegate().is_none());
    let att_native = att_slot.lock().unwrap().take();
    drop(att_native);
}

#[test]
fn tray_dropped_in_menu_opened_keeps_button_target_and_skips_popup() { crate::testing::on_main(); }

fn tray_dropped_in_menu_opened_keeps_button_target_and_skips_popup_on_main(mtm: MainThreadMarker) {
    let (tray, watch, seen): (Slot<Native>, Slot<_>, Arc<Mutex<Vec<bool>>>) = Default::default();
    let spec = TraySpec::new("dev.rune.drop-open", "Drop", TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]))
        .menu(vec![TrayItem::action("a", "A")]);
    let on_event = drop_tray_then_check::<ButtonTarget>(&tray, &watch, &seen, |e| *e == TrayEvent::MenuOpened);
    let (native, fake, target) = new_with_fake(mtm, spec, 22.0, on_event).unwrap();
    *watch.lock().unwrap() = Some(OnMain(objc2::rc::Weak::from_retained(&target)));
    *tray.lock().unwrap() = Some(native);
    let raw = Retained::as_ptr(&target);
    drop(target);
    // SAFETY: `ITEMS` keeps the target alive at least until the callback drops the tray.
    unsafe { (*raw).handle_click(mtm, MacClickAction::ShowMenu) };
    assert_eq!(*seen.lock().unwrap(), [true], "the target outlives the callback that dropped the tray");
    assert!(fake.removed.get());
    assert!(fake.popped_menus.borrow().is_empty(), "removed tray must not pop up a menu");
    let freed = watch.lock().unwrap().take().is_some_and(|w| w.0.load().is_none());
    assert!(freed, "the target is released once the click returns");
}

crate::testing::register_main_thread_tests! {
    fake_host_lifecycle_menu_tooltip_clicks_and_drop => fake_host_lifecycle_menu_tooltip_clicks_and_drop_on_main,
    callback_panic_is_caught_and_reentrant_menu_click_is_ignored => callback_panic_is_caught_and_reentrant_menu_click_is_ignored_on_main,
    fake_host_set_icon_set_title_rect_and_check_menu_items => fake_host_set_icon_set_title_rect_and_check_menu_items_on_main,
    set_highlighted_survives_icon_title_and_menu_updates => set_highlighted_survives_icon_title_and_menu_updates_on_main,
    tray_dropped_in_its_activate_callback_keeps_the_button_target_until_the_click_returns => tray_dropped_in_its_activate_callback_keeps_the_button_target_until_the_click_returns_on_main,
    tray_dropped_in_its_menu_callback_keeps_the_menu_target_until_the_pick_returns => tray_dropped_in_its_menu_callback_keeps_the_menu_target_until_the_pick_returns_on_main,
    menu_on_primary_click_attaches_refills_detaches_and_reapplies_highlight => menu_on_primary_click_attaches_refills_detaches_and_reapplies_highlight_on_main,
    set_accessibility_label_updates_host_with_spec_id_and_subsequent_icons => set_accessibility_label_updates_host_with_spec_id_and_subsequent_icons_on_main,
    tray_dropped_in_attached_menu_callback_keeps_menu_target_until_pick_returns => tray_dropped_in_attached_menu_callback_keeps_menu_target_until_pick_returns_on_main,
    menu_opened_refreshes_popup_and_attached_menus_before_display => menu_opened_refreshes_popup_and_attached_menus_before_display_on_main,
    tray_dropped_in_menu_opened_keeps_button_target_and_skips_popup => tray_dropped_in_menu_opened_keeps_button_target_and_skips_popup_on_main,
}
