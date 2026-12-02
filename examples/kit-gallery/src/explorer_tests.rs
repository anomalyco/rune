//! Headless regression tests for the interactive `kit-gallery` explorer mode.

use super::*;

fn duplicate_paths(rt: &rune::Runtime<G>) -> Vec<String> {
    rt.elements()
        .into_iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.contains("#dup")) || e.path.contains("#dup"))
        .map(|e| e.path)
        .collect()
}

fn explorer_runtime() -> rune::Runtime<G> {
    let mut rt = build_app().headless_runtime((1120.0, 720.0), rune::Env::new(true, 1.0));
    rt.update(|s, _| {
        s.explorer = true;
    });
    rt.frame(0.0);
    rt
}

#[test]
fn explorer_renders_sidebar_toolbar_and_switches_stories() {
    let mut rt = explorer_runtime();
    assert!(rt.find("explorer-topbar").is_some(), "topbar mounts in explorer mode");
    assert!(rt.find("explorer-sidebar").is_some(), "sidebar mounts in explorer mode");
    assert!(rt.find("explorer-story-all").is_some(), "All stories row mounts");
    assert!(duplicate_paths(&rt).is_empty(), "no duplicate keys in explorer index: {:?}", duplicate_paths(&rt));

    // Filter to button variants and click the story row in the sidebar.
    rt.update(|s, _| s.search = rune::TextEdit::new("button variants"));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let (x, y) = rt.find("explorer-story-ui-button--variants").expect("filtered button variants row");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert_eq!(rt.state.story, "ui-button--variants");
    assert!(rt.find("explorer-story-header").is_some(), "single-story header mounts");
    assert!(duplicate_paths(&rt).is_empty(), "no duplicate keys on isolated story");

    // Step to next story and return to All stories.
    let (nx, ny) = rt.find("explorer-next").expect("next story button");
    rt.pointer_down(nx, ny);
    rt.pointer_up(nx, ny);
    rt.frame(0.0);
    assert_ne!(rt.state.story, "ui-button--variants");
    assert_ne!(rt.state.story, "index");

    let (ax, ay) = rt.find("explorer-back-all").expect("back to all stories button");
    rt.pointer_down(ax, ay);
    rt.pointer_up(ax, ay);
    rt.frame(0.0);
    assert_eq!(rt.state.story, "index");
}

#[test]
fn explorer_filters_and_switches_appearance_and_kit() {
    let button_hits = explorer::filtered_stories("button");
    assert!(button_hits.contains(&"ui-button--variants"));
    assert!(!button_hits.contains(&"rune-diff--custom"));

    let mut rt = explorer_runtime();
    rt.update(|s, _| {
        s.appearance = explorer::Appearance::Light;
        explorer::ThemeChoice::Neutral.apply(s);
    });
    rt.frame(0.0);
    assert!(!rt.state.appearance.resolve(true), "Light override ignores dark system theme");
    assert!(rt.state.neutral && !rt.state.palette);

    rt.update(|s, _| {
        s.appearance = explorer::Appearance::Dark;
        explorer::ThemeChoice::Palette.apply(s);
    });
    rt.frame(0.0);
    assert!(rt.state.appearance.resolve(false), "Dark override ignores light system theme");
    assert!(!rt.state.neutral && rt.state.palette);
    assert!(duplicate_paths(&rt).is_empty(), "no duplicate keys after switching kit");

    // Toggle sidebar collapsed and back open.
    let (tx, ty) = rt.find("explorer-sidebar-toggle").expect("sidebar toggle button");
    rt.pointer_down(tx, ty);
    rt.pointer_up(tx, ty);
    rt.frame(0.0);
    assert!(!rt.state.sidebar_open);
    assert!(rt.find("explorer-sidebar").is_none());

    let (tx2, ty2) = rt.find("explorer-sidebar-toggle").expect("sidebar toggle button");
    rt.pointer_down(tx2, ty2);
    rt.pointer_up(tx2, ty2);
    rt.frame(0.0);
    assert!(rt.state.sidebar_open);
    assert!(rt.find("explorer-sidebar").is_some());
}
