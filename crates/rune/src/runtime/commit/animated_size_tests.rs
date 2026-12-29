//! Deterministic unit tests for declarative `El::animated_width`, `El::animated_height`, and
//! `El::animated_height_auto` transitions: zero-commit in-place relayout, sibling text reflow,
//! `stick_bottom` preservation, mid-flight reversal, instant snapping (`Spring::NONE`,
//! `Anim::INSTANT`, zero-duration tweens, `Tx::instant`, `Tx::settle`, reduced motion), clipping
//! during collapse/expand, `Dimension::auto()` restoration on settle, and sanitization guards.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use crate::color::Color;
use crate::el::{col, el, row, text};
use crate::{
    Anim, AnimExt, Curve, Cx, Easing, El, Env, GrowthSpec, Runtime, ScrollSpec, Spring, TextStyle,
    Tx,
};

const BG: Color = Color {
    r: 0.1,
    g: 0.12,
    b: 0.15,
    a: 1.0,
};
const PANEL: Color = Color {
    r: 0.18,
    g: 0.2,
    b: 0.24,
    a: 1.0,
};
const ACCENT: Color = Color {
    r: 0.3,
    g: 0.6,
    b: 0.95,
    a: 1.0,
};
const WHITE: Color = Color {
    r: 1.0,
    g: 1.0,
    b: 1.0,
    a: 1.0,
};

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

fn node_is_collapsing<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    rt.core()
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
        .collapsing()
}

fn node_height_is_auto<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    let n = rt
        .core()
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"));
    rt.core()
        .commit
        .layout
        .style(n.taffy)
        .size()
        .height
        .is_auto()
}

#[test]
fn animated_size_preserves_el_node_and_tx_sizes() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
    assert!(std::mem::size_of::<crate::runtime::Node>() <= 104,
        "Node must remain <= 104 bytes"
    );
    assert!(
        std::mem::size_of::<Tx>() <= 400,
        "Tx grew past 400 bytes: {}",
        std::mem::size_of::<Tx>()
    );
}

#[test]
fn animated_width_reflows_text_pins_stick_bottom_and_settles_with_zero_extra_commits() {
    struct App {
        open: bool,
        builds: Arc<AtomicUsize>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.builds.fetch_add(1, Ordering::Relaxed);
        let mut stack = col()
            .key("stack")
            .w_full()
            .gap(4.0)
            .growth(GrowthSpec::default());
        for i in 0..8 {
            stack = stack.child(
                col().key(format!("row_{i}")).w_full().padding(4.0).child(
                    text(format!(
                        "Message {i}: a fairly long timeline paragraph that wraps into extra lines as the pane narrows."
                    ))
                    .wrap()
                    .w_full()
                    .font(TextStyle::new(13.0, 400.0))
                    .color(WHITE),
                ),
            );
        }
        let target_w = if s.open { 320.0 } else { 80.0 };
        row()
            .w_full()
            .h_full()
            .child(
                el().key("sidebar")
                    .h_full()
                    .fill(PANEL)
                    .animated_width(target_w, Spring::new(0.2, 0.0)),
            )
            .child(
                col()
                    .key("scroller")
                    .grow(1.0)
                    .min_w(0.0)
                    .h_full()
                    .fill(BG)
                    .scroll(ScrollSpec { stick_bottom: true })
                    .child(stack),
            )
    }

    let builds = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(
        App {
            open: false,
            builds: builds.clone(),
        },
        view,
        (520.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    assert!(
        !rt.animating,
        "mount must land immediately without animating"
    );
    assert!((rect_of(&rt, "sidebar")[2] - 80.0).abs() < 1e-2);
    let scroll_info = |rt: &Runtime<App>| {
        rt.core()
            .scroll_samples()
            .into_iter()
            .find(|p| p.path.ends_with("scroller"))
            .expect("scroller")
    };
    let s0 = scroll_info(&rt);
    assert!(s0.pinned && (s0.offset_y - s0.max_y).abs() < 1e-2);

    rt.update(|s, tx| {
        s.open = true;
        tx.animated();
    });
    let active = rt.frame(0.05);
    assert!(active, "animated_width should animate on target change");
    let commits_after_toggle = rt.stats.commits;
    let builds_after_toggle = builds.load(Ordering::Relaxed);
    let mid_w = rect_of(&rt, "sidebar")[2];
    assert!(
        mid_w > 81.0 && mid_w < 319.0,
        "expected mid-flight width in (80, 320), got {mid_w}"
    );
    assert!(
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("sidebar"))
            .unwrap()
            .moving,
        "ElementInfo::moving must reflect active animated_width"
    );

    for _ in 0..80 {
        rt.frame(1.0 / 60.0);
    }
    assert!((rect_of(&rt, "sidebar")[2] - 320.0).abs() < 0.2);
    assert!(!rt.animating, "animated_width must settle to idle");
    assert_eq!(
        rt.stats.commits, commits_after_toggle,
        "zero extra commits while animating"
    );
    assert_eq!(
        builds.load(Ordering::Relaxed),
        builds_after_toggle,
        "zero extra view() calls"
    );
    let s1 = scroll_info(&rt);
    assert!(
        s1.max_y > s0.max_y + 20.0,
        "sibling text should reflow taller"
    );
    assert!(
        s1.pinned && (s1.offset_y - s1.max_y).abs() < 1e-2,
        "stick_bottom stays pinned"
    );

    let gen_before = rt.core().frame.live_layout_gen;
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(rt.core().frame.live_layout_gen, gen_before);
}

#[test]
fn animated_width_and_height_reverse_mid_flight_and_support_tweens() {
    struct App {
        w: f32,
        h: f32,
        unrelated: u32,
        use_tween: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let anim: Anim = if s.use_tween {
            Curve::tween(0.24, Easing::EASE_OUT).into()
        } else {
            Spring::new(0.25, 0.0).into()
        };
        col()
            .w_full()
            .h_full()
            .child(
                el().key("box")
                    .fill(ACCENT)
                    .animated_width(s.w, anim)
                    .animated_height(s.h, anim),
            )
            .child(text(format!("{}", s.unrelated)).key("counter").color(WHITE))
    }

    let mut rt = Runtime::new(
        App {
            w: 40.0,
            h: 20.0,
            unrelated: 0,
            use_tween: false,
        },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);

    rt.update(|s, _| {
        s.w = 280.0;
        s.h = 180.0;
    });
    assert!(rt.frame(0.06));
    let mid_r = rect_of(&rt, "box");
    assert!(mid_r[2] > 42.0 && mid_r[2] < 278.0);
    assert!(mid_r[3] > 22.0 && mid_r[3] < 178.0);

    rt.update(|s, _| s.unrelated += 1);
    assert!(rt.frame(0.01));
    let after_unrelated = rect_of(&rt, "box");
    assert!(after_unrelated[2] > mid_r[2] && after_unrelated[2] < 278.0);

    rt.update(|s, _| {
        s.w = 60.0;
        s.h = 30.0;
    });
    assert!(rt.frame(0.01));
    let rev_r = rect_of(&rt, "box");
    assert!(
        (rev_r[2] - after_unrelated[2]).abs() < 40.0,
        "reversal must not jump: {rev_r:?}"
    );

    for _ in 0..100 {
        rt.frame(1.0 / 60.0);
    }
    assert!((rect_of(&rt, "box")[2] - 60.0).abs() < 0.2);
    assert!((rect_of(&rt, "box")[3] - 30.0).abs() < 0.2);
    assert!(!rt.animating);

    rt.update(|s, _| {
        s.use_tween = true;
        s.w = 220.0;
    });
    assert!(rt.frame(0.08));
    let tw = rect_of(&rt, "box")[2];
    assert!(
        tw > 61.0 && tw < 219.0,
        "expected mid-tween width, got {tw}"
    );
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    assert!((rect_of(&rt, "box")[2] - 220.0).abs() < 0.2);
    assert!(!rt.animating);
}

#[test]
fn animated_size_snaps_on_instant_none_reduced_motion_and_sanitizes_inputs() {
    struct App {
        w: f32,
        anim: Anim,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().w_full().h_full().child(
            el().key("box")
                .w(120.0)
                .h(40.0)
                .fill(ACCENT)
                .animated_width(s.w, s.anim),
        )
    }

    let mut rt = Runtime::new(
        App {
            w: f32::NAN,
            anim: Spring::new(0.2, 0.0).into(),
        },
        view,
        (400.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    assert!((rect_of(&rt, "box")[2] - 120.0).abs() < 1e-2);
    assert!(!rt.animating);

    rt.update(|s, _| {
        s.w = 240.0;
        s.anim = Spring::NONE.into();
    });
    assert!(!rt.frame(1.0 / 60.0));
    assert!((rect_of(&rt, "box")[2] - 240.0).abs() < 1e-2);

    for anim in [Anim::INSTANT, Curve::tween(0.0, Easing::EASE_OUT).into()] {
        let next = if (rect_of(&rt, "box")[2] - 240.0).abs() < 1.0 {
            90.0
        } else {
            240.0
        };
        rt.update(|s, _| {
            s.w = next;
            s.anim = anim;
        });
        assert!(!rt.frame(1.0 / 60.0));
        assert!((rect_of(&rt, "box")[2] - next).abs() < 1e-2);
    }

    let kept = rect_of(&rt, "box")[2];
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        rt.update(|s, _| s.w = bad);
        assert!(!rt.frame(1.0 / 60.0));
        assert!(
            (rect_of(&rt, "box")[2] - kept).abs() < 1e-2,
            "bad={bad} must preserve width"
        );
    }

    rt.update(|s, _| {
        s.w = -50.0;
        s.anim = Spring::NONE.into();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rect_of(&rt, "box")[2].to_bits(), 0.0_f32.to_bits());

    rt.update(|s, tx| {
        s.w = 180.0;
        s.anim = Spring::new(0.25, 0.0).into();
        tx.instant();
    });
    assert!(!rt.frame(1.0 / 60.0));
    assert!((rect_of(&rt, "box")[2] - 180.0).abs() < 1e-2);

    rt.update(|s, tx| {
        s.w = 100.0;
        tx.settle();
    });
    assert!(!rt.frame(1.0 / 60.0));
    assert!((rect_of(&rt, "box")[2] - 100.0).abs() < 1e-2);

    rt.set_system_reduced_motion(true);
    rt.update(|s, _| {
        s.w = 260.0;
        s.anim = Spring::new(0.3, 0.0).delay(0.15);
    });
    assert!(!rt.frame(1.0 / 60.0));
    assert!((rect_of(&rt, "box")[2] - 260.0).abs() < 1e-2);
}

#[test]
fn animated_height_auto_opens_closes_clips_reverses_and_restores_auto() {
    struct App {
        open: bool,
        content_h: f32,
        anim: Anim,
        unrelated: u32,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .w_full()
            .h_full()
            .child(
                col()
                    .key("panel")
                    .w_full()
                    .fill(PANEL)
                    .animated_height_auto(s.open, s.anim)
                    .child(el().key("inner").w_full().h(s.content_h).fill(ACCENT)),
            )
            .child(el().key("after").w_full().h(20.0).fill(BG))
            .child(text(format!("{}", s.unrelated)).key("u").color(WHITE))
    }

    let mut rt = Runtime::new(
        App {
            open: false,
            content_h: 140.0,
            anim: Spring::new(0.2, 0.0).into(),
            unrelated: 0,
        },
        view,
        (300.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    assert!(!rt.animating);
    assert_eq!(rect_of(&rt, "panel")[3], 0.0);
    assert_eq!(rect_of(&rt, "after")[1], 0.0);
    assert!(
        node_is_collapsing(&rt, "panel"),
        "closed collapsible must clip children"
    );

    rt.update(|s, _| s.open = true);
    assert!(rt.frame(0.05));
    let mid = rect_of(&rt, "panel")[3];
    assert!(
        mid > 1.0 && mid < 139.0,
        "expected mid-open height in (0, 140), got {mid}"
    );
    assert!((rect_of(&rt, "after")[1] - mid).abs() < 1e-2);
    assert!(
        node_is_collapsing(&rt, "panel"),
        "opening collapsible must clip while animating"
    );

    rt.update(|s, _| s.unrelated += 1);
    assert!(rt.frame(0.005));
    let mid2 = rect_of(&rt, "panel")[3];
    assert!(
        mid2 > mid && mid2 < 139.0,
        "unrelated commit must not jump mid-open: {mid2}"
    );

    rt.update(|s, _| s.open = false);
    assert!(rt.frame(0.01));
    assert!(node_is_collapsing(&rt, "panel"));
    for _ in 0..80 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rect_of(&rt, "panel")[3].abs() < 0.2);
    assert!(!rt.animating);
    assert!(node_is_collapsing(&rt, "panel"));

    rt.update(|s, _| s.open = true);
    assert!(rt.frame(0.05));
    let commits_open = rt.stats.commits;
    for _ in 0..80 {
        rt.frame(1.0 / 60.0);
    }
    assert!((rect_of(&rt, "panel")[3] - 140.0).abs() < 0.2);
    assert!(!rt.animating);
    assert_eq!(
        rt.stats.commits, commits_open,
        "zero extra commits while opening"
    );
    assert!(
        node_height_is_auto(&rt, "panel"),
        "settled open must restore Dimension::auto()"
    );
    assert!(
        !node_is_collapsing(&rt, "panel"),
        "settled open must clear temporary clip"
    );

    // Bare Runtime defaults to Commit::Animate; land the plain child's growth to verify panel tracks auto.
    rt.update(|s, tx| {
        s.content_h = 200.0;
        tx.instant();
    });
    assert!(!rt.frame(1.0 / 60.0));
    assert!((rect_of(&rt, "panel")[3] - 200.0).abs() < 1e-2);
    assert!(node_height_is_auto(&rt, "panel"));

    rt.update(|s, _| s.open = false);
    assert!(rt.frame(0.01));
    let close_start = rect_of(&rt, "panel")[3];
    assert!(
        close_start > 150.0 && close_start < 200.0,
        "close should start near 200, got {close_start}"
    );
    assert!(node_is_collapsing(&rt, "panel"));

    rt.set_system_reduced_motion(true);
    rt.update(|s, _| s.open = true);
    assert!(!rt.frame(1.0 / 60.0));
    assert!((rect_of(&rt, "panel")[3] - 200.0).abs() < 1e-2);
    assert!(node_height_is_auto(&rt, "panel"));
    assert!(!node_is_collapsing(&rt, "panel"));

    rt.set_system_reduced_motion(false);
    rt.update(|s, tx| {
        s.content_h = 0.0;
        s.open = false;
        tx.settle();
    });
    rt.frame(0.0);
    rt.update(|s, _| s.open = true);
    assert!(!rt.frame(1.0 / 60.0));
    assert!(node_height_is_auto(&rt, "panel"));
    assert!(!node_is_collapsing(&rt, "panel"));
}

#[test]
fn decay_curve_normalizes_to_instant_and_reaches_requested_target_from_rest() {
    struct State {
        w: f32,
        h: f32,
        open: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let decay = Curve::Decay(crate::Decay::IOS_NORMAL);
        col()
            .size(400.0, 400.0)
            .child(
                el().key("box")
                    .fill(ACCENT)
                    .animated_width(s.w, decay)
                    .animated_height(s.h, decay),
            )
            .child(
                col()
                    .key("panel")
                    .w(200.0)
                    .fill(PANEL)
                    .animated_height_auto(s.open, decay)
                    .child(el().w_full().h(120.0)),
            )
    }

    let mut rt = Runtime::new(
        State {
            w: 40.0,
            h: 20.0,
            open: false,
        },
        view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    assert!((rect_of(&rt, "box")[2] - 40.0).abs() < 1e-2);
    assert!((rect_of(&rt, "box")[3] - 20.0).abs() < 1e-2);
    assert!(rect_of(&rt, "panel")[3].abs() < 1e-2);

    rt.update(|s, _| {
        s.w = 180.0;
        s.h = 90.0;
        s.open = true;
    });
    assert!(!rt.frame(1.0 / 60.0));
    assert!((rect_of(&rt, "box")[2] - 180.0).abs() < 1e-2);
    assert!((rect_of(&rt, "box")[3] - 90.0).abs() < 1e-2);
    assert!((rect_of(&rt, "panel")[3] - 120.0).abs() < 1e-2);
    assert!(node_height_is_auto(&rt, "panel"));
    assert!(!node_is_collapsing(&rt, "panel"));
}

#[test]
fn animated_size_preserves_pending_target_across_back_to_back_commits() {
    struct App {
        w: f32,
        h: f32,
        unrelated: u32,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let anim = Spring::new(0.25, 0.0);
        col()
            .w_full()
            .h_full()
            .child(
                el().key("box")
                    .fill(ACCENT)
                    .animated_width(s.w, anim)
                    .animated_height(s.h, anim),
            )
            .child(text(format!("{}", s.unrelated)).key("u").color(WHITE))
    }

    let mut rt = Runtime::new(
        App {
            w: 40.0,
            h: 20.0,
            unrelated: 0,
        },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    assert!((rect_of(&rt, "box")[2] - 40.0).abs() < 1e-2);
    assert!((rect_of(&rt, "box")[3] - 20.0).abs() < 1e-2);

    // Commit 1 changes target A -> B; commit 2 runs before any frame with the same target B.
    let mut anim_tx = Tx::default();
    anim_tx.animated();
    rt.state.w = 240.0;
    rt.state.h = 160.0;
    rt.commit(&anim_tx);
    rt.state.unrelated += 1;
    rt.commit(&anim_tx);

    assert!(
        rt.frame(0.06),
        "pending animated width/height must still start after a second commit before a frame"
    );
    let mid = rect_of(&rt, "box");
    assert!(
        mid[2] > 42.0 && mid[2] < 238.0,
        "expected mid-flight width in (40, 240), got {}",
        mid[2]
    );
    assert!(
        mid[3] > 22.0 && mid[3] < 158.0,
        "expected mid-flight height in (20, 160), got {}",
        mid[3]
    );
    for _ in 0..100 {
        rt.frame(1.0 / 60.0);
    }
    assert!((rect_of(&rt, "box")[2] - 240.0).abs() < 0.2);
    assert!((rect_of(&rt, "box")[3] - 160.0).abs() < 0.2);
    assert!(!rt.animating);

    // An instant change followed by an unrelated animated commit before a frame must still snap.
    let mut instant_tx = Tx::default();
    instant_tx.instant();
    rt.state.w = 100.0;
    rt.state.h = 50.0;
    rt.commit(&instant_tx);
    rt.state.unrelated += 1;
    rt.commit(&anim_tx);

    assert!(!rt.frame(1.0 / 60.0), "pending instant snap must not animate");
    assert!((rect_of(&rt, "box")[2] - 100.0).abs() < 1e-2);
    assert!((rect_of(&rt, "box")[3] - 50.0).abs() < 1e-2);

    // Same invariant across two commits while the window is hidden (live latching paused).
    rt.set_live_visible(false);
    rt.update(|s, tx| {
        s.w = 300.0;
        tx.animated();
    });
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.unrelated += 1;
        tx.animated();
    });
    rt.frame(0.0);
    rt.set_live_visible(true);
    assert!(
        rt.frame(0.06),
        "pending animated width must survive back-to-back hidden commits"
    );
    let hidden_mid = rect_of(&rt, "box")[2];
    assert!(
        hidden_mid > 102.0 && hidden_mid < 298.0,
        "expected mid-flight width in (100, 300), got {hidden_mid}"
    );
    for _ in 0..100 {
        rt.frame(1.0 / 60.0);
    }
    assert!((rect_of(&rt, "box")[2] - 300.0).abs() < 0.2);
    assert!(!rt.animating);
}

#[test]
fn animated_height_auto_preserves_pending_open_and_close_across_back_to_back_commits() {
    struct App {
        open: bool,
        unrelated: u32,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .w_full()
            .h_full()
            .child(
                col()
                    .key("panel")
                    .w_full()
                    .fill(PANEL)
                    .animated_height_auto(s.open, Spring::new(0.2, 0.0))
                    .child(el().w_full().h(140.0).fill(ACCENT)),
            )
            .child(text(format!("{}", s.unrelated)).key("u").color(WHITE))
    }

    let mut rt = Runtime::new(
        App {
            open: false,
            unrelated: 0,
        },
        view,
        (300.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    assert_eq!(rect_of(&rt, "panel")[3], 0.0);

    let mut anim_tx = Tx::default();
    anim_tx.animated();

    // Closed -> open, then unrelated commit before a frame: must still animate open (not snap).
    rt.state.open = true;
    rt.commit(&anim_tx);
    rt.state.unrelated += 1;
    rt.commit(&anim_tx);
    assert!(rt.frame(0.05), "pending auto-open must animate, not snap");
    let mid_open = rect_of(&rt, "panel")[3];
    assert!(
        mid_open > 1.0 && mid_open < 139.0,
        "expected mid-open height in (0, 140), got {mid_open}"
    );
    assert!(node_is_collapsing(&rt, "panel"));
    for _ in 0..80 {
        rt.frame(1.0 / 60.0);
    }
    assert!((rect_of(&rt, "panel")[3] - 140.0).abs() < 0.2);
    assert!(node_height_is_auto(&rt, "panel"));
    assert!(!node_is_collapsing(&rt, "panel"));

    // Open -> closed, then unrelated commit before a frame: must still animate closed (not drop).
    rt.state.open = false;
    rt.commit(&anim_tx);
    rt.state.unrelated += 1;
    rt.commit(&anim_tx);
    assert!(rt.frame(0.05), "pending auto-close must not be dropped");
    let mid_close = rect_of(&rt, "panel")[3];
    assert!(
        mid_close > 1.0 && mid_close < 139.0,
        "expected mid-close height in (0, 140), got {mid_close}"
    );
    assert!(node_is_collapsing(&rt, "panel"));
    for _ in 0..80 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rect_of(&rt, "panel")[3].abs() < 0.2);
    assert!(!rt.animating);

    // Closed -> open -> closed before a frame: must stay at 0 without jumping to 140.
    rt.state.open = true;
    rt.commit(&anim_tx);
    rt.state.open = false;
    rt.commit(&anim_tx);
    assert!(!rt.frame(0.01), "cancelled pre-frame open must not animate from 140");
    assert!(rect_of(&rt, "panel")[3].abs() < 0.2);
}
