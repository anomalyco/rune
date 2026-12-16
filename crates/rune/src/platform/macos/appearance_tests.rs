use super::*;
use objc2::AnyThread;
use objc2_foundation::NSString;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct TestDefaultsSuite {
    name: Retained<NSString>,
    defaults: Retained<NSUserDefaults>,
}

impl TestDefaultsSuite {
    fn new(suffix: &str) -> Self {
        let name = NSString::from_str(&format!(
            "co.anomaly.rune.appearance-test.{}.{suffix}",
            std::process::id(),
        ));
        let defaults = NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&name))
            .expect("initWithSuiteName:");
        Self { name, defaults }
    }

    fn set_interface_style(&self, value: Option<&str>) {
        let key = ns_string!("AppleInterfaceStyle");
        match value {
            Some(v) => {
                let ns = NSString::from_str(v);
                // SAFETY: `NSString` is a property-list value accepted by `NSUserDefaults`.
                unsafe { self.defaults.setObject_forKey(Some(&ns), key) };
            }
            None => self.defaults.removeObjectForKey(key),
        }
    }

    fn set_switches_automatically(&self, value: Option<bool>) {
        let key = ns_string!("AppleInterfaceStyleSwitchesAutomatically");
        match value {
            Some(v) => self.defaults.setBool_forKey(v, key),
            None => self.defaults.removeObjectForKey(key),
        }
    }
}

impl Drop for TestDefaultsSuite {
    fn drop(&mut self) {
        self.defaults.removePersistentDomainForName(&self.name);
    }
}

#[test]
fn resolves_light_dark_system_and_unknown_appearances() {
    objc2::rc::autoreleasepool(|_| {
        let light =
            resolve_appearance(crate::ColorScheme::Light).expect("resolve Light appearance");
        assert_eq!(light.name().to_string(), "NSAppearanceNameAqua");

        let dark =
            resolve_appearance(crate::ColorScheme::Dark).expect("resolve Dark appearance");
        assert_eq!(dark.name().to_string(), "NSAppearanceNameDarkAqua");

        assert!(resolve_appearance(crate::ColorScheme::System).is_none());
        assert!(resolve_appearance_named(None).is_none());
        assert!(resolve_appearance_named(Some("")).is_none());
        assert!(resolve_appearance_named(Some("NSAppearanceNameVibrantDark")).is_none());
        assert!(resolve_appearance_named(Some("co.anomaly.rune.UnknownAppearance")).is_none());

        if let Some(mtm) = MainThreadMarker::new() {
            let menu = objc2_app_kit::NSMenu::new(mtm);
            set_object_appearance(&*menu, crate::ColorScheme::Light);
            assert_eq!(
                menu.appearance().map(|a| a.name().to_string()).as_deref(),
                Some("NSAppearanceNameAqua"),
            );
            set_object_appearance(&*menu, crate::ColorScheme::Dark);
            assert_eq!(
                menu.appearance().map(|a| a.name().to_string()).as_deref(),
                Some("NSAppearanceNameDarkAqua"),
            );
            set_object_appearance(&*menu, crate::ColorScheme::System);
            assert!(menu.appearance().is_none());
        } else {
            set_app_appearance(crate::ColorScheme::Dark);
            set_app_appearance(crate::ColorScheme::System);
        }
    });
}

#[test]
fn reads_apple_interface_style_independently_of_baseline() {
    let sampled = sample_system_dark();
    assert_eq!(reread_system_dark(), sampled);
    assert_eq!(system_dark(), sampled);

    let defaults_baseline =
        read_system_dark_with(&NSUserDefaults::standardUserDefaults(), None, None);
    let suite = TestDefaultsSuite::new("read");
    let other = TestDefaultsSuite::new("read-isolated");
    suite.set_switches_automatically(Some(false));
    other.set_switches_automatically(Some(false));
    assert_eq!(read_system_dark_with(&suite.defaults, None, None), defaults_baseline);
    assert_eq!(read_system_dark_with(&other.defaults, None, None), defaults_baseline);

    suite.set_interface_style(Some("Dark"));
    assert!(read_system_dark_with(&suite.defaults, None, None));
    assert_eq!(read_system_dark_with(&other.defaults, None, None), defaults_baseline);

    suite.set_interface_style(Some("dark"));
    assert!(read_system_dark_with(&suite.defaults, None, None));

    suite.set_interface_style(Some("  Dark \n"));
    assert!(read_system_dark_with(&suite.defaults, None, None));

    suite.set_interface_style(Some("Light"));
    assert!(!read_system_dark_with(&suite.defaults, None, None));

    suite.set_interface_style(Some(""));
    assert!(!read_system_dark_with(&suite.defaults, None, None));

    suite.set_interface_style(None);
    assert_eq!(read_system_dark_with(&suite.defaults, None, None), defaults_baseline);
}

#[test]
fn live_effective_appearance_overrides_stale_auto_defaults() {
    let light = resolve_appearance(crate::ColorScheme::Light).expect("resolve Light");
    let dark = resolve_appearance(crate::ColorScheme::Dark).expect("resolve Dark");
    assert_eq!(appearance_is_dark(&light), Some(false));
    assert_eq!(appearance_is_dark(&dark), Some(true));

    let suite = TestDefaultsSuite::new("auto-stale");
    suite.set_switches_automatically(Some(true));
    suite.set_interface_style(Some("Dark"));

    // Stale AppleInterfaceStyle="Dark" under Auto yields to live Aqua effectiveAppearance.
    assert!(!read_system_dark_with(
        &suite.defaults,
        appearance_is_dark(&light),
        Some(true),
    ));

    // When an app-wide override masks NSApp.effectiveAppearance under Auto, preserve cached OS
    // dark state rather than regressing to stale AppleInterfaceStyle="Dark".
    assert!(!read_system_dark_with(&suite.defaults, None, Some(false)));

    // Stale Light/absent AppleInterfaceStyle under Auto yields to live DarkAqua appearance.
    suite.set_interface_style(None);
    assert!(read_system_dark_with(
        &suite.defaults,
        appearance_is_dark(&dark),
        Some(false),
    ));
    assert!(read_system_dark_with(&suite.defaults, None, Some(true)));

    // Under Manual appearance (SwitchesAutomatically=false), defaults track OS flips even
    // when an app-wide override masks NSApp.effectiveAppearance.
    suite.set_switches_automatically(Some(false));
    suite.set_interface_style(Some("Dark"));
    assert!(read_system_dark_with(&suite.defaults, None, Some(false)));
    suite.set_interface_style(Some("Light"));
    assert!(!read_system_dark_with(&suite.defaults, None, Some(true)));
}

#[test]
fn theme_observer_refreshes_cache_dedupes_and_removes_on_drop() {
    let center_cls =
        AnyClass::get(c"NSNotificationCenter").expect("NSNotificationCenter class");
    // SAFETY: `NSNotificationCenter`'s `+new` returns a fresh retained instance.
    let center: Retained<AnyObject> = unsafe { msg_send![center_cls, new] };
    let suite = Rc::new(TestDefaultsSuite::new("observer"));
    suite.set_switches_automatically(Some(false));
    suite.set_interface_style(Some("Light"));

    let cache = Arc::new(MacSystemDarkCache::new());
    assert!(!cache.get_or_init(|| read_system_dark_with(&suite.defaults, None, None)));

    let redraws = Arc::new(AtomicUsize::new(0));
    let suite_cb = suite.clone();
    let cache_cb = cache.clone();
    let redraws_cb = redraws.clone();

    let observer = ThemeObserver::register(center.clone(), std::ptr::null(), move || {
        let dark = read_system_dark_with(&suite_cb.defaults, None, cache_cb.get());
        if cache_cb.refresh(dark).1 {
            redraws_cb.fetch_add(1, Ordering::SeqCst);
        }
    })
    .expect("register ThemeObserver");

    let post = || {
        // SAFETY: `center` is a live `NSNotificationCenter` owned by this test; null queue
        // delivers synchronously on the posting thread.
        unsafe {
            let _: () = msg_send![
                &*center,
                postNotificationName: ns_string!("AppleInterfaceThemeChangedNotification"),
                object: std::ptr::null::<AnyObject>()
            ];
        }
    };

    // Light -> Dark triggers one redraw and updates the cache.
    suite.set_interface_style(Some("Dark"));
    post();
    assert!(cache.get_or_init(|| unreachable!()));
    assert_eq!(redraws.load(Ordering::SeqCst), 1);

    // Duplicate notification with unchanged Dark triggers no redraw.
    post();
    assert_eq!(redraws.load(Ordering::SeqCst), 1);

    // Dark -> Light triggers a second redraw.
    suite.set_interface_style(Some("Light"));
    post();
    assert!(!cache.get_or_init(|| unreachable!()));
    assert_eq!(redraws.load(Ordering::SeqCst), 2);

    // Dropping the observer detaches it cleanly.
    drop(observer);
    suite.set_interface_style(Some("Dark"));
    post();
    assert!(!cache.get_or_init(|| unreachable!()));
    assert_eq!(redraws.load(Ordering::SeqCst), 2);
}
