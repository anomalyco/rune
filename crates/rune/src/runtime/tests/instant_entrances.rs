//! `El::instant_entrances` and `El::mount_whole`: subtree-wide entrance suppression on every
//! commit (`instant_entrances`) vs on the subtree's mounting or reviving commit only
//! (`mount_whole`), keeping later entrances, exits, layout motion, and portals consistent.
use super::*;
use crate::{Color, OverlayTarget, TextStyle, memo, text};
use rune_motion::Transition;

#[derive(Default)]
struct App {
    open: bool,
    instant: bool,
}

fn view(s: &App, _: &mut Cx<App>) -> El {
    let mut root = col().key("root").size(300.0, 200.0);
    if s.instant {
        root = root.instant_entrances();
    }
    if s.open {
        root = root.child(
            col().key("panel").absolute(20.0, 20.0).size(200.0, 100.0).fill(Color::WHITE)
                .transition(Transition::scale(0.9).combined(Transition::opacity()))
                .child(el().key("row").size(100.0, 20.0).fill(Color::WHITE)),
        );
    }
    root
}

fn info_of<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn opacity_of<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<f32> {
    info_of(rt, key).map(|e| e.opacity)
}

fn phase_of<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<PresencePhase> {
    let id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key))?.id;
    rt.core().scene_phase(id)
}

fn reveal_fading_of<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    let Some(id) = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).map(|n| n.id) else {
        return false;
    };
    rt.motion.reveal_fading(id)
}

fn opened(instant: bool) -> Runtime<App> {
    let mut rt = Runtime::new(App { instant, ..Default::default() }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, tx| {
        tx.animated();
        s.open = true;
    });
    rt.frame(1.0 / 120.0);
    rt
}

#[test]
fn gained_elements_mount_whole_and_still_leave_on_their_transition() {
    // Without it, the same commit fades and scales the panel in.
    let rt = opened(false);
    assert!(opacity_of(&rt, "panel").unwrap() < 0.5, "control: the panel's entrance plays");

    let mut rt = opened(true);
    assert_eq!(opacity_of(&rt, "panel"), Some(1.0), "the panel mounts whole");
    assert_eq!(opacity_of(&rt, "row"), Some(1.0), "and so does what it holds");
    let scale = info_of(&rt, "panel").unwrap().scale;
    assert!((scale - 1.0).abs() < 1e-4, "no scale entrance either: {scale}");

    rt.update(|s, tx| {
        tx.animated();
        s.open = false;
    });
    rt.frame(1.0 / 120.0);
    let leaving = opacity_of(&rt, "panel").expect("still on screen while it leaves");
    assert!(leaving < 1.0, "its exit still fades: {leaving}");
}

struct RouteApp {
    route: u8,
    later_plain: bool,
    later_scaled: bool,
    later_delayed: bool,
    stream: String,
}

fn route_view(s: &RouteApp, _: &mut Cx<RouteApp>) -> El {
    let mut root = col().key("root").size(360.0, 320.0);
    if s.route == 0 {
        root = root.child(
            col().key("page-a").size(300.0, 60.0).fill(Color::WHITE)
                .mount_whole()
                .child(
                    el().key("a-card").size(120.0, 30.0).fill(Color::WHITE)
                        .transition(Transition::scale(0.85).combined(Transition::opacity())),
                ),
        );
    } else {
        let mut page = col().key("page-b").size(300.0, 140.0).fill(Color::WHITE).mount_whole()
            .child(el().key("init-plain").size(80.0, 20.0).fill(Color::WHITE))
            .child(
                el().key("init-scaled").size(80.0, 20.0).fill(Color::WHITE)
                    .transition(Transition::scale(0.85).combined(Transition::offset(0.0, 20.0)).combined(Transition::opacity())),
            )
            .child(el().key("init-delayed").size(80.0, 20.0).fill(Color::WHITE).enter_delay(0.25))
            .child(text(s.stream.clone()).key("stream").w(260.0).font(TextStyle::new(14.0, 400.0)).reveal(0.25));
        if s.later_plain {
            page = page.child(el().key("later-plain").size(80.0, 20.0).fill(Color::WHITE));
        }
        if s.later_scaled {
            page = page.child(
                el().key("later-scaled").size(80.0, 20.0).fill(Color::WHITE)
                    .transition(Transition::scale(0.85).combined(Transition::offset(0.0, 20.0)).combined(Transition::opacity())),
            );
        }
        if s.later_delayed {
            page = page.child(el().key("later-delayed").size(80.0, 20.0).fill(Color::WHITE).enter_delay(0.25));
        }
        root = root.child(page);
    }
    root.child(el().key("sibling").size(300.0, 24.0).fill(Color::WHITE))
}

#[test]
fn mount_whole_route_switch_lands_initial_subtree_and_animates_later_entrances() {
    let mut rt = Runtime::new(
        RouteApp { route: 0, later_plain: false, later_scaled: false, later_delayed: false, stream: "hello world".into() },
        route_view,
        (360.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Animated route switch: page-b and every initial child land whole; page-a still exits and sibling slides.
    rt.update(|s, tx| {
        tx.animated();
        s.route = 1;
    });
    rt.frame(1.0 / 120.0);

    for k in ["page-b", "init-plain", "init-scaled", "init-delayed", "stream"] {
        assert_eq!(opacity_of(&rt, k), Some(1.0), "{k} must mount whole on route switch");
        assert_eq!(phase_of(&rt, k), Some(PresencePhase::Present), "{k} must be Present immediately");
    }
    let scaled = info_of(&rt, "init-scaled").unwrap();
    assert!((scaled.scale - 1.0).abs() < 1e-4, "init-scaled scale must land: {}", scaled.scale);
    assert!((scaled.rect[1] - scaled.target[1]).abs() < 0.5, "init-scaled offset must land: {:?}", (scaled.rect[1], scaled.target[1]));
    assert!(!reveal_fading_of(&rt, "stream"), "initial reveal text must land whole");

    let leaving = info_of(&rt, "page-a").expect("page-a still fading out");
    assert!(leaving.exiting && leaving.opacity < 1.0, "page-a exit fade must still play");
    let sib = info_of(&rt, "sibling").unwrap();
    assert!((sib.rect[1] - sib.target[1]).abs() > 1.0, "sibling layout spring must stay animated: {:?}", (sib.rect[1], sib.target[1]));

    // Later commit while page-b is already mounted: new children and appended reveal words animate!
    rt.update(|s, tx| {
        tx.animated();
        s.later_plain = true;
        s.later_scaled = true;
        s.later_delayed = true;
        s.stream.push_str(" more words");
    });
    rt.frame(1.0 / 120.0);

    let lp = info_of(&rt, "later-plain").unwrap();
    assert!(lp.opacity < 0.5, "later plain child must fade in: {}", lp.opacity);
    assert_eq!(phase_of(&rt, "later-plain"), Some(PresencePhase::Entering));

    let ls = info_of(&rt, "later-scaled").unwrap();
    assert!(ls.opacity < 0.5 && ls.scale < 0.99, "later scaled child must animate: op={} scale={}", ls.opacity, ls.scale);
    assert!((ls.rect[1] - ls.target[1]).abs() > 1.0, "later offset child must animate: {:?}", (ls.rect[1], ls.target[1]));

    let ld = info_of(&rt, "later-delayed").unwrap();
    assert!(ld.opacity < 0.01, "later delayed child must honour enter_delay: {}", ld.opacity);
    assert_eq!(phase_of(&rt, "later-delayed"), Some(PresencePhase::Entering));
    assert!(reveal_fading_of(&rt, "stream"), "later appended words must reveal-animate");

    // Removing a child later still plays its exit transition (`frame` takes elapsed dt).
    rt.frame(0.5);
    rt.update(|s, tx| {
        tx.animated();
        s.later_plain = false;
    });
    rt.frame(1.0 / 120.0);
    let gone = info_of(&rt, "later-plain").expect("later-plain still fading out");
    assert!(gone.exiting && gone.opacity < 1.0, "later child exit must still fade");
}

#[test]
fn mount_whole_revives_mid_exit_subtree_whole() {
    let mut rt = Runtime::new(
        RouteApp { route: 0, later_plain: false, later_scaled: false, later_delayed: false, stream: String::new() },
        route_view,
        (360.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Switch A -> B so A is mid-exit.
    rt.update(|s, tx| { tx.animated(); s.route = 1; });
    rt.frame(1.0 / 120.0);
    assert!(matches!(phase_of(&rt, "page-a"), Some(PresencePhase::Exiting { .. })));
    assert!(opacity_of(&rt, "page-a").unwrap() < 1.0);

    // Switch B -> A before A finishes exiting: A and its scaled child must revive whole immediately.
    rt.update(|s, tx| { tx.animated(); s.route = 0; });
    rt.frame(1.0 / 120.0);
    assert_eq!(phase_of(&rt, "page-a"), Some(PresencePhase::Present));
    assert_eq!(opacity_of(&rt, "page-a"), Some(1.0));
    let card = info_of(&rt, "a-card").unwrap();
    assert_eq!(phase_of(&rt, "a-card"), Some(PresencePhase::Present));
    assert_eq!(card.opacity, 1.0);
    assert!((card.scale - 1.0).abs() < 1e-4, "revived child scale must snap to 1.0: {}", card.scale);
}

#[derive(Default)]
struct MemoNestApp {
    mounted: bool,
    ver: u32,
    nested: bool,
    outer_toast: bool,
    unrelated: u32,
}

fn memo_nest_view(s: &MemoNestApp, _: &mut Cx<MemoNestApp>) -> El {
    let mut root = col().key("root").size(320.0, 240.0);
    if s.mounted {
        let nested = s.nested;
        let outer_toast = s.outer_toast;
        let page = memo("mw-page", (s.ver, nested, outer_toast), move || {
            let mut p = col().size(280.0, 180.0).fill(Color::WHITE).mount_whole()
                .child(el().key("base").size(80.0, 20.0).fill(Color::WHITE));
            if nested {
                p = p.child(
                    col().key("inner").size(160.0, 60.0).fill(Color::WHITE).mount_whole()
                        .child(
                            el().key("inner-child").size(80.0, 20.0).fill(Color::WHITE)
                                .transition(Transition::scale(0.85).combined(Transition::opacity())),
                        ),
                );
            }
            if outer_toast {
                p = p.child(el().key("outer-toast").size(80.0, 20.0).fill(Color::WHITE));
            }
            p
        });
        root = root.child(page);
    }
    root.child(text(format!("u{}", s.unrelated)).key("u"))
}

#[test]
fn mount_whole_memo_reuse_remount_and_nested_mount_whole() {
    let mut rt = Runtime::new(MemoNestApp::default(), memo_nest_view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Mount memoized page whole.
    rt.update(|s, tx| { tx.animated(); s.mounted = true; });
    rt.frame(1.0 / 120.0);
    assert_eq!(opacity_of(&rt, "mw-page"), Some(1.0));
    assert_eq!(opacity_of(&rt, "base"), Some(1.0));

    // Both alternating summary mount_whole buffers are pre-warmed on mount so steady-state commits
    // never reallocate either buffer or whole_mounted.
    let (p_cap0, p_ptr0, n_cap0, n_ptr0, w_cap0, w_ptr0) = rt.commit.mount_whole_buffer_caps();
    assert!(p_cap0 >= 1 && n_cap0 >= 1, "both alternating mount_whole summary buffers must be pre-warmed");
    let (lazy_empty, mark_allocs) = rt.commit.probe_steady_mount_whole(&rt.tree, &rt.scene, crate::tooling::test_alloc::allocs);
    assert!(lazy_empty && mark_allocs == 0, "steady-state mark_mounting_whole_subtrees must not allocate");

    // Steady-state memo reuse hits: alternating buffers swap the same allocations with zero growth.
    rt.update(|s, tx| { tx.animated(); s.unrelated += 1; });
    rt.frame(1.0 / 120.0);
    assert_eq!(phase_of(&rt, "mw-page"), Some(PresencePhase::Present));
    assert_eq!(
        rt.commit.mount_whole_buffer_caps(),
        (n_cap0, n_ptr0, p_cap0, p_ptr0, w_cap0, w_ptr0),
        "first steady-state commit must reuse pre-warmed alternating summary and scratch buffers",
    );
    rt.update(|s, tx| { tx.animated(); s.unrelated += 1; });
    rt.frame(1.0 / 120.0);
    assert_eq!(
        rt.commit.mount_whole_buffer_caps(),
        (p_cap0, p_ptr0, n_cap0, n_ptr0, w_cap0, w_ptr0),
        "subsequent steady-state commits must keep exact mount_whole buffer capacities and pointers",
    );

    // Later commit adds nested mount_whole subtree + plain outer sibling under the already-mounted page.
    rt.update(|s, tx| { tx.animated(); s.nested = true; s.outer_toast = true; });
    rt.frame(1.0 / 120.0);
    assert_eq!(opacity_of(&rt, "inner"), Some(1.0), "nested mount_whole mounts whole");
    let ic = info_of(&rt, "inner-child").unwrap();
    assert_eq!(ic.opacity, 1.0);
    assert!((ic.scale - 1.0).abs() < 1e-4, "nested mount_whole child lands scale");
    assert!(opacity_of(&rt, "outer-toast").unwrap() < 0.5, "sibling outside nested mount_whole still animates");

    // Unmount and settle, then remount from memo: must mount whole again.
    rt.update(|s, tx| { tx.settle(); s.mounted = false; });
    rt.frame(1.0 / 120.0);
    assert!(info_of(&rt, "mw-page").is_none());

    rt.update(|s, tx| { tx.animated(); s.mounted = true; s.nested = false; s.outer_toast = false; });
    rt.frame(1.0 / 120.0);
    assert_eq!(opacity_of(&rt, "mw-page"), Some(1.0), "remounted page mounts whole again");
    assert_eq!(opacity_of(&rt, "base"), Some(1.0));
}

const POPOVERS: OverlayTarget = OverlayTarget::new("mw-popovers");

#[derive(Default)]
struct PortalApp {
    page_open: bool,
    later_portal: bool,
}

fn portal_view(s: &PortalApp, _: &mut Cx<PortalApp>) -> El {
    let mut root = col().key("root").size(320.0, 240.0)
        // OverlayTarget precedes the mount_whole owner in tree order.
        .child(el().key("host").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).overlay_target(POPOVERS));
    if s.page_open {
        let mut trigger = el().key("trigger").size(80.0, 24.0).fill(Color::WHITE).portal(
            POPOVERS,
            col().key("init-pop").size(120.0, 60.0).fill(Color::WHITE)
                .transition(Transition::scale(0.85).combined(Transition::opacity()))
                .child(el().key("init-pop-row").size(80.0, 20.0).fill(Color::WHITE)),
        );
        if s.later_portal {
            trigger = trigger.portal(
                POPOVERS,
                col().key("later-pop").size(120.0, 60.0).fill(Color::WHITE)
                    .transition(Transition::scale(0.85).combined(Transition::opacity())),
            );
        }
        root = root.child(col().key("page").size(200.0, 120.0).mount_whole().child(trigger));
    }
    root
}

#[test]
fn mount_whole_lands_owned_portal_on_mount_and_animates_later_portal() {
    let mut rt = Runtime::new(PortalApp::default(), portal_view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Mounting page with an owned portal lands the portal and its children even though host precedes page.
    rt.update(|s, tx| { tx.animated(); s.page_open = true; });
    rt.frame(1.0 / 120.0);
    let ip = info_of(&rt, "init-pop").unwrap();
    assert_eq!(ip.opacity, 1.0, "owned portal must mount whole with its mount_whole subtree");
    assert!((ip.scale - 1.0).abs() < 1e-4, "owned portal scale must land: {}", ip.scale);
    assert_eq!(phase_of(&rt, "init-pop"), Some(PresencePhase::Present));
    assert_eq!(opacity_of(&rt, "init-pop-row"), Some(1.0));

    // Later commit while page is already mounted: newly opened portal plays its entrance.
    rt.update(|s, tx| { tx.animated(); s.later_portal = true; });
    rt.frame(1.0 / 120.0);
    let lp = info_of(&rt, "later-pop").unwrap();
    assert!(lp.opacity < 0.5 && lp.scale < 0.99, "later-opened portal must animate: op={} scale={}", lp.opacity, lp.scale);
    assert_eq!(phase_of(&rt, "later-pop"), Some(PresencePhase::Entering));
}

#[test]
fn mount_whole_preserves_el_and_node_size_locks() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must stay packed at 160 bytes");
        assert!(std::mem::size_of::<Node>() <= 104, "Node must stay <= 104 bytes");
    }
}
