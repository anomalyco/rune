//! Tests for [`TabStrip`] keyboard reorder (`Alt+Arrow` / `Alt+Shift+Arrow`, RTL, partitions),
//! [`TabStripMetrics`] / [`TabStrip::tab_radius`], and [`TabStrip::scroll_bar`] /
//! [`TabStrip::scroll_bar_styled`].

use rune::{Direction, El, Env, Key, KeyEvent, Mods, PaintCommand, Runtime, col};

use super::*;
use crate::{Radius, ScrollBarStyle, TabStripMetrics};

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

#[test]
fn tab_strip_keyboard_reorder_alt_and_alt_shift_respects_partitions_and_rtl() {
    struct App {
        tabs: Vec<(&'static str, &'static str, bool)>,
        active: usize,
        dir: Direction,
        enabled: bool,
    }

    fn view(s: &App, _: &mut rune::Cx<App>) -> El {
        let k = Kit::neutral(true);
        let items = s.tabs.iter().map(|&(id, title, pinned)| TabItem::new(id, title).pinned(pinned));
        let strip = TabStrip::new("strip", TabOrientation::Horizontal)
            .tabs(items)
            .active(s.tabs.get(s.active).map(|t| t.0))
            .viewport_width(Some(400.0))
            .keyboard_reorder(s.enabled)
            .on_reorder(|a: &mut App, r, _| {
                let item = a.tabs.remove(r.from);
                a.tabs.insert(r.to, item);
                a.active = r.to;
            })
            .build(&k);
        col().dir(s.dir).size(400.0, 60.0).child(strip)
    }

    let init = App {
        tabs: vec![("p", "Pinned", true), ("a", "Alpha", false), ("b", "Beta", false), ("c", "Gamma", false)],
        active: 1,
        dir: Direction::Ltr,
        enabled: true,
    };
    let mut rt = Runtime::new(init, view, (400.0, 60.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Focus Alpha (`t-a`) and press Alt+Right -> moves to index 2.
    rt.update(|_, tx| tx.focus("t-a", true));
    settle(&mut rt);
    rt.key(KeyEvent { key: Key::Right, mods: Mods { alt: true, ..Mods::default() } });
    settle(&mut rt);
    assert_eq!(rt.state.tabs.iter().map(|t| t.0).collect::<Vec<_>>(), vec!["p", "b", "a", "c"]);

    // Alt+Shift+Right moves to index 3.
    rt.key(KeyEvent { key: Key::Right, mods: Mods { alt: true, shift: true, ..Mods::default() } });
    settle(&mut rt);
    assert_eq!(rt.state.tabs.iter().map(|t| t.0).collect::<Vec<_>>(), vec!["p", "b", "c", "a"]);

    // Alt+Left twice returns to index 1; a third Alt+Left stays blocked by the pinned partition.
    for _ in 0..3 {
        rt.key(KeyEvent { key: Key::Left, mods: Mods { alt: true, ..Mods::default() } });
        settle(&mut rt);
    }
    assert_eq!(rt.state.tabs.iter().map(|t| t.0).collect::<Vec<_>>(), vec!["p", "a", "b", "c"]);

    // In RTL, Alt+Left moves forward (1 -> 2) and Alt+Right moves backward (2 -> 1).
    rt.update(|s, _| s.dir = Direction::Rtl);
    settle(&mut rt);
    rt.update(|_, tx| tx.focus("t-a", true));
    settle(&mut rt);
    rt.key(KeyEvent { key: Key::Left, mods: Mods { alt: true, ..Mods::default() } });
    settle(&mut rt);
    assert_eq!(rt.state.tabs.iter().map(|t| t.0).collect::<Vec<_>>(), vec!["p", "b", "a", "c"]);
    rt.key(KeyEvent { key: Key::Right, mods: Mods { alt: true, shift: true, ..Mods::default() } });
    settle(&mut rt);
    assert_eq!(rt.state.tabs.iter().map(|t| t.0).collect::<Vec<_>>(), vec!["p", "a", "b", "c"]);

    // Disabling `keyboard_reorder(false)` leaves order untouched.
    rt.update(|s, _| {
        s.dir = Direction::Ltr;
        s.enabled = false;
    });
    settle(&mut rt);
    rt.update(|_, tx| tx.focus("t-a", true));
    settle(&mut rt);
    rt.key(KeyEvent { key: Key::Right, mods: Mods { alt: true, ..Mods::default() } });
    settle(&mut rt);
    assert_eq!(rt.state.tabs.iter().map(|t| t.0).collect::<Vec<_>>(), vec!["p", "a", "b", "c"]);
}

#[test]
fn tab_strip_radius_follows_metrics_square_and_override() {
    let k_default = Kit::neutral(true);
    assert_eq!(TabStripMetrics::kit(&k_default).radius, 6.0);

    let mut k_square = Kit::neutral(true);
    k_square.radius = Radius::square();
    assert_eq!(TabStripMetrics::kit(&k_square).radius, 0.0);

    struct App {
        square: bool,
        metrics_override: Option<f32>,
        builder_override: Option<f32>,
    }

    fn view(s: &App, _: &mut rune::Cx<App>) -> El {
        let mut k = Kit::neutral(true);
        if s.square {
            k.radius = Radius::square();
        }
        if let Some(r) = s.metrics_override {
            k.metrics.tab_strip = Some(TabStripMetrics { radius: r });
        }
        let mut strip = TabStrip::<App>::new("strip", TabOrientation::Horizontal)
            .tabs([TabItem::new("a", "Alpha")])
            .active(Some("a"))
            .viewport_width(Some(240.0));
        if let Some(r) = s.builder_override {
            strip = strip.tab_radius(r);
        }
        col().size(240.0, 48.0).child(strip.build(&k))
    }

    let pill_radius = |app: App| -> f32 {
        let mut rt = Runtime::new(app, view, (240.0, 48.0), Env::new(true, 1.0));
        let snap = rt.frame_snapshot(0.0);
        let idx = rt
            .elements()
            .iter()
            .position(|e| e.path.ends_with("/t-a/pill"))
            .expect("pill element");
        snap.snapshot
            .commands
            .iter()
            .find_map(|cmd| match cmd {
                PaintCommand::Fill { element_index: Some(ei), shape, .. } if *ei == idx => Some(shape.radii[0]),
                _ => None,
            })
            .expect("pill fill rect")
    };

    assert!((pill_radius(App { square: false, metrics_override: None, builder_override: None }) - 6.0).abs() < 1e-3);
    assert!(pill_radius(App { square: true, metrics_override: None, builder_override: None }).abs() < 1e-3);
    assert!((pill_radius(App { square: true, metrics_override: Some(3.0), builder_override: None }) - 3.0).abs() < 1e-3);
    assert!((pill_radius(App { square: false, metrics_override: Some(3.0), builder_override: Some(9.0) }) - 9.0).abs() < 1e-3);
}

#[test]
fn tab_strip_scroll_bar_and_styled_top_edge_attach_cleanly() {
    fn horiz_view(_: &(), _: &mut rune::Cx<()>) -> El {
        let k = Kit::neutral(true);
        let tabs = (0..12).map(|i| TabItem::new(format!("t{i}"), format!("Tab Number {i}")));
        let style = ScrollBarStyle::from_kit(&k).top().always_visible();
        col().size(200.0, 48.0).child(
            TabStrip::<()>::new("hstrip", TabOrientation::Horizontal)
                .tabs(tabs)
                .overflow(TabOverflow::Scroll { fade_width: 0.0 })
                .viewport_width(Some(200.0))
                .scroll_bar_styled(style)
                .build(&k),
        )
    }

    let mut rt = Runtime::new((), horiz_view, (200.0, 48.0), Env::new(true, 1.0));
    settle(&mut rt);
    let track = find_el(&rt, "scroll-bar").expect("horizontal top scroll-bar track");
    assert!(track.rect[2] > 0.0, "overflowing horizontal tab strip should draw top scroll bar: {:?}", track.rect);
    assert!(track.rect[1].abs() < 0.5, "top() scroll bar should sit at y=0: {:?}", track.rect);

    fn vert_view(_: &(), _: &mut rune::Cx<()>) -> El {
        let k = Kit::neutral(true);
        let tabs = (0..20).map(|i| TabItem::new(format!("v{i}"), format!("Vertical {i}")));
        col().size(180.0, 120.0).child(
            TabStrip::<()>::new("vstrip", TabOrientation::Vertical)
                .tabs(tabs)
                .scroll_bar(true)
                .build(&k),
        )
    }

    let mut vrt = Runtime::new((), vert_view, (180.0, 120.0), Env::new(true, 1.0));
    vrt.set_system_scroll_bars(rune::ScrollBars::Always);
    settle(&mut vrt);
    let vtrack = find_el(&vrt, "scroll-bar").expect("vertical tab strip scroll-bar track");
    assert!(vtrack.rect[3] > 0.0, "overflowing vertical tab strip should draw scroll bar: {:?}", vtrack.rect);
}

#[test]
fn tab_item_close_label_overrides_default_and_tab_words_and_ignores_blank() {
    fn view(custom_words: &bool, _: &mut rune::Cx<bool>) -> El {
        let k = Kit::neutral(true);
        let mut strip = TabStrip::<bool>::new("tabs", TabOrientation::Horizontal)
            .tabs(vec![
                TabItem::new("a", "Alpha").close_label("Close Alpha"),
                TabItem::new("b", "Beta"),
                TabItem::new("c", "Gamma").close_label("   "),
            ])
            .on_close(|_: &mut bool, _, _| {});
        if *custom_words {
            strip = strip.words(TabWords { close: "Dismiss tab", ..TabWords::default() });
        }
        col().size(480.0, 48.0).child(strip.build(&k))
    }
    let close_label_of = |rt: &Runtime<bool>, tab_key: &str| {
        let needle = format!("/{tab_key}/");
        rt.elements()
            .into_iter()
            .find(|e| e.path.contains(&needle) && e.role == "button")
            .unwrap_or_else(|| panic!("missing close button for {tab_key}"))
            .label
    };
    let mut rt = Runtime::new(false, view, (480.0, 48.0), Env::new(true, 1.0));
    settle(&mut rt);
    let default_close = rune::labels::label(rune::Label::CloseTab);
    assert_eq!(close_label_of(&rt, "t-a").as_deref(), Some("Close Alpha"));
    assert_eq!(close_label_of(&rt, "t-b").as_deref(), Some(default_close.as_str()));
    assert_eq!(close_label_of(&rt, "t-c").as_deref(), Some(default_close.as_str()));

    rt.update(|s, _| *s = true);
    settle(&mut rt);
    assert_eq!(close_label_of(&rt, "t-a").as_deref(), Some("Close Alpha"));
    assert_eq!(close_label_of(&rt, "t-b").as_deref(), Some("Dismiss tab"));
    assert_eq!(close_label_of(&rt, "t-c").as_deref(), Some("Dismiss tab"));
}