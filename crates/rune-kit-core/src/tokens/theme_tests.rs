use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use rune::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, memo, row, text};

use super::*;

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

fn tinted(c: Color) -> KitTheme {
    KitTheme::new(move |env| {
        let mut kit = Kit::neutral(env.dark);
        kit.c.text_base = c;
        if env.increased_contrast {
            kit = kit.increased_contrast();
        }
        kit
    })
}

struct App {
    main: KitTheme,
    sidebar: KitTheme,
    seen: Rc<RefCell<Vec<(Color, bool)>>>,
    kept: Rc<RefCell<Option<Weak<Kit>>>>,
    main_builds: Rc<Cell<u32>>,
    side_builds: Rc<Cell<u32>>,
    outside_builds: Rc<Cell<u32>>,
}

impl App {
    fn new() -> Self {
        Self {
            main: tinted(RED),
            sidebar: tinted(BLUE),
            seen: Rc::default(),
            kept: Rc::default(),
            main_builds: Rc::default(),
            side_builds: Rc::default(),
            outside_builds: Rc::default(),
        }
    }
}

fn view(s: &App, cx: &mut Cx<App>) -> El {
    let note = |k: &Kit| s.seen.borrow_mut().push((k.c.text_base, k.dark));
    note(&cx.kit());
    let ob = s.outside_builds.clone();
    let outside = memo("outside", 0, move || {
        ob.set(ob.get() + 1);
        el()
    });
    let main = cx.with_kit(&s.main, |cx| {
        let k = cx.kit();
        note(&k);
        *s.kept.borrow_mut() = Some(Rc::downgrade(&k));
        let mb = s.main_builds.clone();
        let body = memo("body", 0, move || {
            mb.set(mb.get() + 1);
            el()
        });
        let side = cx.with_kit(&s.sidebar, |cx| {
            note(&cx.kit());
            el()
        });
        note(&cx.kit());
        col().child(body).child(side)
    });
    let sibling_side = cx.with_kit(&s.sidebar, |cx| {
        let k = cx.kit();
        let sb = s.side_builds.clone();
        memo("sibling-side", 0, move || {
            sb.set(sb.get() + 1);
            text("side").color(k.c.text_base)
        })
    });
    row().child(outside).child(main).child(sibling_side)
}

struct Probe {
    seen: Rc<RefCell<Vec<(Color, bool)>>>,
    kept: Rc<RefCell<Option<Weak<Kit>>>>,
    main_builds: Rc<Cell<u32>>,
    side_builds: Rc<Cell<u32>>,
    outside_builds: Rc<Cell<u32>>,
}

fn runtime() -> (Runtime<App>, Probe) {
    let app = App::new();
    let probe = Probe {
        seen: app.seen.clone(),
        kept: app.kept.clone(),
        main_builds: app.main_builds.clone(),
        side_builds: app.side_builds.clone(),
        outside_builds: app.outside_builds.clone(),
    };
    (Runtime::new(app, view, (240.0, 120.0), Env::new(true, 1.0)), probe)
}

#[test]
fn multi_theme_subtree_reads_innermost_and_neutral_outside() {
    let (mut rt, p) = runtime();
    rt.frame(0.0);
    let neutral = Kit::neutral(true).c.text_base;
    assert_eq!(
        *p.seen.borrow(),
        vec![(neutral, true), (RED, true), (BLUE, true), (RED, true)]
    );
}

#[test]
fn kits_follow_window_appearance_and_increased_contrast() {
    let (mut rt, p) = runtime();
    rt.frame(0.0);
    p.seen.borrow_mut().clear();

    rt.set_system_dark(false);
    rt.frame(1.0 / 60.0);
    assert!(p.seen.borrow().iter().all(|&(_, dark)| !dark), "{:?}", p.seen.borrow());
    let builds_after_light = p.main_builds.get();

    rt.set_system_increased_contrast(true);
    rt.frame(2.0 / 60.0);
    assert!(p.main_builds.get() > builds_after_light, "increased contrast must rebuild memos");
}

#[test]
fn replacing_theme_frees_kits_and_rebuilds_only_affected_subtree_incl_aba() {
    let (mut rt, p) = runtime();
    let orig_main = rt.state.main.clone();
    let green = tinted(GREEN);

    rt.frame(0.0);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!((p.outside_builds.get(), p.main_builds.get(), p.side_builds.get()), (1, 1, 1));

    // A -> B: rebuilds main, leaves outside and independent sibling sidebar untouched.
    rt.update(|s, _| s.main = green.clone());
    rt.frame(2.0 / 60.0);
    assert_eq!((p.outside_builds.get(), p.main_builds.get(), p.side_builds.get()), (1, 2, 1));

    // B -> A (ABA): rebuilds main again!
    rt.update(|s, _| s.main = orig_main.clone());
    rt.frame(3.0 / 60.0);
    assert_eq!((p.outside_builds.get(), p.main_builds.get(), p.side_builds.get()), (1, 3, 1));

    // Drop the last external handle to `orig_main`, replace with fresh theme -> kits freed.
    let old = p.kept.borrow().clone().expect("kit weak ref");
    drop(orig_main);
    rt.update(|s, _| s.main = tinted(RED));
    rt.frame(4.0 / 60.0);
    assert_eq!(p.main_builds.get(), 4, "equal but fresh KitTheme must rebuild memos");
    assert!(old.upgrade().is_none(), "replaced KitTheme's cached kits must be freed");
}

#[test]
fn panic_inside_with_kit_restores_outer_kit() {
    struct S {
        outer: KitTheme,
        inner: KitTheme,
    }
    let mut rt = Runtime::new(
        S { outer: tinted(RED), inner: tinted(BLUE) },
        |s: &S, cx: &mut Cx<S>| {
            cx.with_kit(&s.outer, |cx| {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    cx.with_kit(&s.inner, |cx| {
                        assert_eq!(cx.kit().c.text_base, BLUE);
                        panic!("boom");
                    });
                }));
                assert!(res.is_err());
                assert_eq!(cx.kit().c.text_base, RED);
                el()
            })
        },
        (100.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);
}

#[test]
fn theme_caches_four_latest_environments_lru_and_drops_on_free() {
    let builds = Rc::new(Cell::new(0));
    let counted = builds.clone();
    let seen_blend = Rc::new(RefCell::new(Vec::new()));
    let blend_log = seen_blend.clone();
    let theme = KitTheme::new(move |env| {
        counted.set(counted.get() + 1);
        blend_log.borrow_mut().push(rune::theme::blends_srgb());
        Kit::neutral(env.dark)
    });

    let env = |i: u8| KitEnv::new(true).accent(Color { r: i as f32 / 8.0, ..RED });
    let first = theme.kit(&env(0));
    for i in 1..4 {
        theme.kit(&env(i));
    }
    // Touching env(0) promotes it to MRU; env(1) is now LRU.
    assert!(Rc::ptr_eq(&first, &theme.kit(&env(0))), "four environments fit");
    assert_eq!(builds.get(), 4);

    // 5th environment evicts env(1), keeping env(0).
    theme.kit(&env(4).srgb_blend(false));
    assert!(!*seen_blend.borrow().last().unwrap());
    assert!(Rc::ptr_eq(&first, &theme.kit(&env(0))), "MRU env(0) stayed cached");
    theme.kit(&env(1));
    assert_eq!(builds.get(), 6, "evicted LRU env(1) rebuilt");

    // Clones share cache and id.
    let cloned = theme.clone();
    assert_eq!(cloned.id(), theme.id());
    assert!(Rc::ptr_eq(&first, &cloned.kit(&env(0))));
    assert!(format!("{theme:?}").contains("KitTheme"));

    let weak = Rc::downgrade(&first);
    drop(first);
    drop(cloned);
    drop(theme);
    assert!(weak.upgrade().is_none(), "dropping last clone frees cached kits");
}

#[test]
fn fixed_theme_returns_same_kit_in_every_environment() {
    let mut custom = Kit::neutral(true);
    custom.c.text_base = GREEN;
    let theme = KitTheme::fixed(custom);
    let dark = theme.kit(&KitEnv::new(true));
    let light = theme.kit(&KitEnv::new(false).increased_contrast(true));
    assert!(Rc::ptr_eq(&dark, &light));
    assert_eq!(dark.c.text_base, GREEN);
}

#[test]
fn with_kit_rebuilds_virtual_rows_memos_on_theme_change() {
    struct S {
        theme: KitTheme,
        builds: Rc<Cell<usize>>,
    }
    let builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        S { theme: tinted(RED), builds: builds.clone() },
        |s: &S, cx: &mut Cx<S>| {
            cx.with_kit(&s.theme, |cx| {
                let kit = cx.kit();
                let b = s.builds.clone();
                col()
                    .key("scroll")
                    .size(120.0, 60.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key("rows")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                2,
                                20.0,
                                |_: &S, i| i.to_string().into(),
                                move |_: &S, i| {
                                    let color = kit.c.text_base;
                                    let b = b.clone();
                                    memo(format!("krow-{i}"), 0, move || {
                                        b.set(b.get() + 1);
                                        text("row").color(color).h(20.0)
                                    })
                                },
                            ),
                    )
            })
        },
        (120.0, 60.0),
        Env::default(),
    );
    rt.frame(0.0);
    assert_eq!(builds.get(), 2);
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(builds.get(), 2);
    rt.update(|s, _| s.theme = tinted(BLUE));
    rt.frame(2.0 / 60.0);
    assert_eq!(builds.get(), 4);
}

#[test]
fn kit_env_and_theme_propagate_system_hour_cycle_and_honor_explicit_pin() {
    use rune::HourCycle;

    struct S {
        theme: KitTheme,
        seen: Rc<Cell<HourCycle>>,
        pinned_seen: Rc<Cell<HourCycle>>,
    }

    let seen = Rc::new(Cell::new(HourCycle::H24));
    let pinned_seen = Rc::new(Cell::new(HourCycle::H24));
    let pinned_theme = KitTheme::new(|env| Kit::neutral(env.dark).with_hour_cycle(HourCycle::H12));

    let mut rt = Runtime::new(
        S { theme: pinned_theme, seen: seen.clone(), pinned_seen: pinned_seen.clone() },
        |s: &S, cx: &mut Cx<S>| {
            s.seen.set(cx.kit().hour_cycle());
            cx.with_kit(&s.theme, |cx| {
                s.pinned_seen.set(cx.kit().hour_cycle());
                el()
            })
        },
        (160.0, 80.0),
        Env::new(true, 1.0),
    );

    rt.set_system_hour_cycle(HourCycle::H12);
    rt.frame(0.0);
    assert_eq!(seen.get(), HourCycle::H12);
    assert_eq!(pinned_seen.get(), HourCycle::H12);

    rt.set_system_hour_cycle(HourCycle::H24);
    rt.frame(1.0 / 60.0);
    assert_eq!(seen.get(), HourCycle::H24);
    assert_eq!(pinned_seen.get(), HourCycle::H12, "explicit Kit::with_hour_cycle overrides KitEnv");
}