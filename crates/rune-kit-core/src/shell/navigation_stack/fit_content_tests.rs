use rune::{Cx, El, Env, Runtime, Tx, col, el, text};

use super::tests::{App, Page, settle, view};
use super::{
    NavigationPage, NavigationPhase, NavigationSizing, NavigationStack, NavigationStackState,
};
use crate::{Button, Kit};

#[test]
fn default_fill_mode_fills_bounded_parent_regardless_of_short_content() {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Step {
        Short,
    }
    struct FillApp {
        nav: NavigationStackState<Step>,
        explicit_fill: bool,
    }
    fn fill_view(s: &FillApp, cx: &mut Cx<FillApp>) -> El {
        let k = Kit::neutral(true);
        let mut stack = NavigationStack::new("fill-nav", &s.nav)
            .with_cx(cx)
            .page(|_| NavigationPage::new("short", "Short", el().key("short-body").w_full().h(60.0)));
        if s.explicit_fill {
            stack = stack.sizing(NavigationSizing::Fill);
        }
        col().size(400.0, 500.0).child(stack.build(&k))
    }

    for explicit_fill in [false, true] {
        let mut rt = Runtime::new(
            FillApp { nav: NavigationStackState::new(Step::Short), explicit_fill },
            fill_view,
            (400.0, 500.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);

        let (rect, _) = rt.presented("fill-nav").expect("fill-nav rect");
        assert!(
            (rect[3] - 500.0).abs() < 0.5,
            "explicit_fill={explicit_fill}: default Fill mode must fill 500pt parent, got {}",
            rect[3]
        );
    }
}

#[test]
fn fit_content_sizes_to_active_page_and_animates_between_steps() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Step {
        Confirm,
        Form,
    }
    struct FitApp {
        nav: NavigationStackState<Step>,
    }
    fn fit_view(s: &FitApp, cx: &mut Cx<FitApp>) -> El {
        let k = Kit::neutral(true);
        let stack = NavigationStack::new("fit-nav", &s.nav)
            .with_cx(cx)
            .fit_content()
            .page(|step| match step {
                Step::Confirm => NavigationPage::new(
                    "confirm",
                    "Confirm",
                    col().key("confirm-body").w_full().h(80.0).child(
                        Button::new("Next")
                            .on_press(|s: &mut FitApp, tx: &mut Tx| {
                                drop(s.nav.push_at(Step::Form, tx.clock()));
                            })
                            .build(&k)
                            .key("next-step"),
                    ),
                ),
                Step::Form => NavigationPage::new(
                    "form",
                    "Details",
                    col().key("form-body").w_full().h(240.0).child(text("Form fields")),
                ),
            })
            .bind(|s: &mut FitApp| &mut s.nav)
            .build(&k);
        col().w_full().h_full().child(col().key("card").w(360.0).child(stack))
    }

    let mut rt = Runtime::new(
        FitApp { nav: NavigationStackState::new(Step::Confirm) },
        fit_view,
        (500.0, 700.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);

    let (bar_rect, _) = rt.presented("fit-nav-bar").expect("fit-nav bar");
    let (nav_step1, _) = rt.presented("fit-nav").expect("fit-nav step 1");
    let (card_step1, _) = rt.presented("card").expect("card step 1");
    let expected_step1 = bar_rect[3] + 80.0;
    let expected_step2 = bar_rect[3] + 240.0;
    assert!(nav_step1[3] > 0.0, "fit_content stack must not collapse to zero");
    assert!(
        (nav_step1[3] - expected_step1).abs() < 0.5,
        "step 1 height: expected {expected_step1}, got {}",
        nav_step1[3]
    );
    assert!(
        (card_step1[3] - expected_step1).abs() < 0.5,
        "card step 1 height: expected {expected_step1}, got {}",
        card_step1[3]
    );

    // Push taller step 2: height springs mid-flight while underlay & scrim stay pinned.
    rt.click("next-step");
    rt.frame(0.05);
    let (mid_grow, _) = rt.presented("fit-nav").expect("fit-nav mid-grow");
    assert!(
        mid_grow[3] > expected_step1 + 5.0 && mid_grow[3] < expected_step2 - 5.0,
        "expected animated height between {expected_step1} and {expected_step2}, got {}",
        mid_grow[3]
    );
    assert!(rt.presented("fit-nav-page-confirm").is_some(), "underlay pinned during push");
    assert!(rt.presented("fit-nav-scrim").is_some(), "scrim pinned during push");

    rt.update(|s, tx| {
        assert!(s.nav.poll(tx.clock() + 10.0));
    });
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let (nav_step2, _) = rt.presented("fit-nav").expect("fit-nav step 2");
    let (card_step2, _) = rt.presented("card").expect("card step 2");
    assert!(
        (nav_step2[3] - expected_step2).abs() < 0.5,
        "step 2 height: expected {expected_step2}, got {}",
        nav_step2[3]
    );
    assert!(
        (card_step2[3] - expected_step2).abs() < 0.5,
        "card step 2 height: expected {expected_step2}, got {}",
        card_step2[3]
    );

    // Pop back to shorter step 1: departing layer stays pinned & sliding while height springs back.
    rt.click("fit-nav-back");
    rt.frame(0.05);
    let (mid_shrink, _) = rt.presented("fit-nav").expect("fit-nav mid-shrink");
    assert!(
        mid_shrink[3] > expected_step1 + 5.0 && mid_shrink[3] < expected_step2 - 5.0,
        "expected animated shrink height between {expected_step1} and {expected_step2}, got {}",
        mid_shrink[3]
    );
    let (departing_rect, _) = rt.presented("fit-nav-page-form").expect("departing step 2");
    assert!(
        departing_rect[0] > mid_shrink[0] + 1.0,
        "departing layer slides horizontally while pinned: {departing_rect:?} vs {mid_shrink:?}"
    );

    rt.update(|s, tx| {
        assert!(s.nav.poll(tx.clock() + 10.0));
    });
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let (nav_back, _) = rt.presented("fit-nav").expect("fit-nav back to step 1");
    let (card_back, _) = rt.presented("card").expect("card back to step 1");
    assert!(
        (nav_back[3] - expected_step1).abs() < 0.5,
        "popped step 1 height: expected {expected_step1}, got {}",
        nav_back[3]
    );
    assert!(
        (card_back[3] - expected_step1).abs() < 0.5,
        "card back to step 1 height: expected {expected_step1}, got {}",
        card_back[3]
    );
}

#[test]
fn fit_content_reduced_motion_updates_height_in_one_commit() {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Step {
        Short,
        Tall,
    }
    struct ReducedFitApp {
        nav: NavigationStackState<Step>,
        stack_reduced: bool,
    }
    fn reduced_view(s: &ReducedFitApp, cx: &mut Cx<ReducedFitApp>) -> El {
        let k = Kit::neutral(true);
        let mut stack = NavigationStack::new("rm-nav", &s.nav)
            .with_cx(cx)
            .fit_content()
            .page(|step| match step {
                Step::Short => NavigationPage::new("short", "Short", el().w_full().h(70.0)),
                Step::Tall => NavigationPage::new("tall", "Tall", el().w_full().h(230.0)),
            })
            .bind(|s: &mut ReducedFitApp| &mut s.nav);
        if s.stack_reduced {
            stack = stack.reduced_motion(true);
        }
        col().w_full().h_full().child(col().w(340.0).child(stack.build(&k)))
    }

    for (system_reduced, stack_reduced) in [(true, false), (false, true)] {
        let mut rt = Runtime::new(
            ReducedFitApp { nav: NavigationStackState::new(Step::Short), stack_reduced },
            reduced_view,
            (480.0, 640.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(system_reduced);
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);

        let (bar_rect, _) = rt.presented("rm-nav-bar").expect("rm-nav bar");
        let h_short = bar_rect[3] + 70.0;
        let h_tall = bar_rect[3] + 230.0;

        rt.update(|s, tx| {
            drop(s.nav.push_at(Step::Tall, tx.clock()));
        });
        rt.frame(1.0 / 60.0);
        let (after_push, _) = rt.presented("rm-nav").expect("rm-nav after push");
        assert!(
            (after_push[3] - h_tall).abs() < 0.5,
            "system={system_reduced} stack={stack_reduced}: push lands in 1 commit: expected {h_tall}, got {}",
            after_push[3]
        );
        assert_eq!(
            rt.presented("rm-nav-page-short").map(|(r, _)| r),
            Some([0.0; 4]),
            "system={system_reduced} stack={stack_reduced}: reduced-motion push hides covered page with zero rect"
        );
        assert!(
            rt.presented("rm-nav-scrim").is_none(),
            "system={system_reduced} stack={stack_reduced}: reduced-motion push must not mount scrim"
        );

        rt.update(|s, tx| {
            drop(s.nav.pop_at(tx.clock()));
        });
        rt.frame(1.0 / 60.0);
        assert!(matches!(rt.state.nav.phase(), NavigationPhase::Popping { .. }));
        let (after_pop, _) = rt.presented("rm-nav").expect("rm-nav after pop");
        assert!(
            (after_pop[3] - h_short).abs() < 0.5,
            "system={system_reduced} stack={stack_reduced}: pop lands in 1 commit: expected {h_short}, got {}",
            after_pop[3]
        );
        assert!(
            rt.presented("rm-nav-page-short").is_some(),
            "system={system_reduced} stack={stack_reduced}: destination page must be mounted"
        );
        assert!(
            rt.presented("rm-nav-page-tall").is_none(),
            "system={system_reduced} stack={stack_reduced}: departing page must not mount over destination during reduced-motion pop"
        );
        assert!(
            rt.presented("rm-nav-scrim").is_none(),
            "system={system_reduced} stack={stack_reduced}: scrim must not mount during reduced-motion pop"
        );
    }
}

#[test]
fn reduced_motion_app_driven_pop_omits_departing_overlay_and_scrim() {
    for (system_reduced, reduced_override) in [(true, false), (false, true)] {
        let mut app = App::new(Page::Home);
        app.reduced_override = reduced_override;
        let mut rt = Runtime::new(app, view, (390.0, 844.0), Env::new(true, 1.0));
        rt.set_system_reduced_motion(system_reduced);
        settle(&mut rt);

        rt.update(|s, tx| {
            drop(s.nav.push_at(Page::Detail(7), tx.clock()));
        });
        rt.frame(1.0 / 60.0);
        assert!(matches!(rt.state.nav.phase(), NavigationPhase::Pushing { .. }));
        assert!(rt.presented("nav-page-detail-7").is_some());
        assert_eq!(
            rt.presented("nav-page-home").map(|(r, _)| r),
            Some([0.0; 4]),
            "system={system_reduced} override={reduced_override}: reduced-motion push hides covered page with zero rect"
        );
        assert!(rt.presented("nav-scrim").is_none());

        rt.update(|s, tx| {
            drop(s.nav.pop_at(tx.clock()));
        });
        rt.frame(1.0 / 60.0);
        assert!(matches!(rt.state.nav.phase(), NavigationPhase::Popping { .. }));
        let (nav_rect, _) = rt.presented("nav").expect("nav root");
        let (dest_rect, _) = rt.presented("nav-page-home").expect("destination page visible");
        assert!(
            dest_rect[2] > 0.0 && dest_rect[3] > 0.0 && (dest_rect[0] - nav_rect[0]).abs() < 0.5,
            "system={system_reduced} override={reduced_override}: destination page visible at zero offset: {dest_rect:?}"
        );
        assert!(
            rt.presented("nav-scrim").is_none(),
            "system={system_reduced} override={reduced_override}: scrim must not mount during reduced-motion pop"
        );
        assert!(
            rt.presented("nav-page-detail-7").is_none(),
            "system={system_reduced} override={reduced_override}: departing page unmounts immediately under reduced motion"
        );
    }
}

#[test]
fn fit_content_respects_hidden_bar_and_bottom_safe_area() {
    struct BareApp {
        nav: NavigationStackState<&'static str>,
        pad_bottom: bool,
    }
    fn bare_view(s: &BareApp, _: &mut Cx<BareApp>) -> El {
        let k = Kit::neutral(true);
        let stack = NavigationStack::new("bare-nav", &s.nav)
            .fit_content()
            .safe_area([12.0, 0.0, 20.0, 0.0])
            .pad_bottom_safe_area(s.pad_bottom)
            .page(|id| NavigationPage::new(*id, *id, el().w_full().h(90.0)).hide_bar(true))
            .build(&k);
        col().w_full().h_full().child(col().w(300.0).child(stack))
    }

    for (pad_bottom, expected_h) in [(true, 110.0), (false, 90.0)] {
        let mut rt = Runtime::new(
            BareApp { nav: NavigationStackState::new("only"), pad_bottom },
            bare_view,
            (400.0, 500.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);
        let (rect, _) = rt.presented("bare-nav").expect("bare-nav rect");
        assert!(
            (rect[3] - expected_h).abs() < 0.5,
            "pad_bottom={pad_bottom}: expected {expected_h}, got {}",
            rect[3]
        );
    }
}
