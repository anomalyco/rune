use crate::app::{App, AppSpec};
use crate::el;
use crate::window::spec::{AnyWindowSpec, WindowSpec, flatten};

fn make_app(windowless: bool, service: Option<&str>) -> App<()> {
    let mut app = App::new(AppSpec::new("test", (100.0, 100.0), || (), |_, _| el()));
    if windowless {
        app = app.windowless();
    }
    if let Some(msg) = service {
        app = app.on_service(msg, |_, _, _| {});
    }
    app
}

fn make_spec(key: &str, app: App<()>) -> WindowSpec<()> {
    WindowSpec::from_app(key, app)
}

#[test]
fn iterative_window_walkers_preserve_branching_order() {
    let a1 = make_app(true, Some("svcA1"));
    let mut a = make_app(true, Some("svcA"));
    a.window(make_spec("a1", a1));
    a.window(make_spec("a2", make_app(true, Some("svcA")))); // duplicate message

    let b = make_app(true, Some("svcB"));

    let mut root = make_app(true, Some("svcRoot"));
    root.window(make_spec("a", a));
    root.window(make_spec("b", b));

    #[cfg(not(target_arch = "wasm32"))]
    {
        assert!(!root.opens_at_launch());
        assert_eq!(
            root.collect_service_messages(),
            vec!["svcRoot", "svcA", "svcA1", "svcB"]
        );
    }

    let flat = flatten([AnyWindowSpec::from(make_spec("root", root))]);
    let keys: Vec<&str> = flat.iter().map(AnyWindowSpec::key).collect();
    assert_eq!(keys, vec!["root", "a", "a1", "a2", "b"]);

    // Verify opens_at_launch finds an open leaf anywhere in the tree.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut branch = make_app(true, None);
        branch.window(make_spec("open-leaf", make_app(false, None)));
        let mut top = make_app(true, None);
        top.window(make_spec("branch", branch));
        assert!(top.opens_at_launch());
        let erased = AnyWindowSpec::from(make_spec("top", top));
        assert!(erased.opens_at_launch());
    }
}

#[test]
fn deep_window_spec_walkers_and_drop_do_not_overflow_stack() {
    const DEPTH: usize = 4_000;

    std::thread::Builder::new()
        .name("deep-window-spec-stack-test".into())
        .stack_size(512 * 1024)
        .spawn(|| {
            // Build a deep chain where every window is windowless except the deepest leaf
            // has a service message; test opens_at_launch, collect_service_messages, and flatten.
            let mut app = make_app(true, Some("leafService"));
            for i in (0..DEPTH).rev() {
                let mut parent = make_app(true, None);
                parent.window(make_spec(&format!("w-{i}"), app));
                app = parent;
            }
            let root = AnyWindowSpec::from(make_spec("root", app));

            #[cfg(not(target_arch = "wasm32"))]
            {
                assert!(!root.opens_at_launch());
                let mut messages = Vec::new();
                root.collect_service_messages(&mut messages);
                assert_eq!(messages, vec!["leafService"]);
            }

            let flat = flatten([root]);
            assert_eq!(flat.len(), DEPTH + 1);
            assert_eq!(flat[0].key(), "root");
            assert_eq!(flat[1].key(), "w-0");
            assert_eq!(flat[DEPTH].key(), format!("w-{}", DEPTH - 1));
            drop(flat);

            #[cfg(any(feature = "tooling", all(debug_assertions, feature = "json")))]
            {
                let mut app_ov = make_app(true, None);
                for i in (0..DEPTH).rev() {
                    let mut parent = make_app(true, None);
                    parent.window(make_spec(&format!("ov-{i}"), app_ov));
                    app_ov = parent;
                }
                let flat_ov = crate::window::spec::flatten_with_overlays([
                    AnyWindowSpec::from(make_spec("root-ov", app_ov)),
                ]);
                assert_eq!(flat_ov.len(), DEPTH + 1);
                assert_eq!(flat_ov[0].key(), "root-ov");
                assert_eq!(flat_ov[DEPTH].key(), format!("ov-{}", DEPTH - 1));
            }

            // Build another deep chain with an open leaf and drop it unflattened via AnyWindowSpec.
            let mut app_open = make_app(false, None);
            for _ in 0..DEPTH {
                let mut parent = make_app(true, None);
                parent.window(make_spec("child", app_open));
                app_open = parent;
            }
            let root_open = AnyWindowSpec::from(make_spec("root-open", app_open));
            #[cfg(not(target_arch = "wasm32"))]
            assert!(root_open.opens_at_launch());
            drop(root_open);

            // Also drop a deep chain directly as App<()> without boxing the root.
            let mut app_direct = make_app(true, None);
            for _ in 0..DEPTH {
                let mut parent = make_app(true, None);
                parent.window(make_spec("child", app_direct));
                app_direct = parent;
            }
            drop(app_direct);
        })
        .expect("spawn deep-window-spec thread")
        .join()
        .expect("deep window spec operations must not overflow the stack");
}
