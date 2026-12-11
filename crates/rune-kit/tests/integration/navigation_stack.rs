//! Integration tests for [`NavigationStack`] layout sizing (`NavigationSizing::Fill` vs
//! [`NavigationStack::fit_content`]) inside `Dialog::fit`, popovers, and fixed containers.

use rune::{Cx, El, Env, Runtime, Tx, col, el, text};
use rune_kit::{
    Button, Dialog, Kit, NavigationPage, NavigationSizing, NavigationStack, NavigationStackState,
    Popover, root,
};

fn assert_near(actual: f32, expected: f32, msg: &str) {
    assert!(
        (actual - expected).abs() < 0.5,
        "{msg}: expected {expected}, got {actual}"
    );
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WizardStep {
    Confirm,
    Details,
}

struct DialogWizard {
    nav: NavigationStackState<WizardStep>,
}

fn wizard_view(s: &DialogWizard, cx: &mut Cx<DialogWizard>) -> El {
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let stack = NavigationStack::new("wizard-nav", &s.nav)
        .with_cx(cx)
        .fit_content()
        .page(|step| match step {
            WizardStep::Confirm => NavigationPage::new(
                "confirm",
                "Confirm",
                col().key("confirm-content").w_full().h(80.0).child(
                    Button::new("Continue")
                        .on_press(|s: &mut DialogWizard, tx: &mut Tx| {
                            drop(s.nav.push_at(WizardStep::Details, tx.clock()));
                        })
                        .build(&k)
                        .key("wizard-next"),
                ),
            ),
            WizardStep::Details => NavigationPage::new(
                "details",
                "Details",
                col().key("details-content").w_full().h(260.0).child(text("Extended form")),
            ),
        })
        .bind(|s: &mut DialogWizard| &mut s.nav)
        .build(&k);

    Dialog::new("wizard", "Setup")
        .open(true)
        .width(420.0)
        .fit()
        .child(stack)
        .build(&k, &mut layer);

    root(col().w_full().h_full(), layer)
}

#[test]
fn default_navigation_stack_keeps_fill_parent_layout() {
    struct BoundedApp {
        nav: NavigationStackState<&'static str>,
        explicit_fill: bool,
    }
    fn bounded_view(s: &BoundedApp, cx: &mut Cx<BoundedApp>) -> El {
        let k = Kit::neutral(true);
        let mut stack = NavigationStack::new("bounded-nav", &s.nav)
            .with_cx(cx)
            .page(|id| NavigationPage::new(*id, "Step 1", el().w_full().h(64.0)));
        if s.explicit_fill {
            stack = stack.sizing(NavigationSizing::Fill);
        }
        col().size(420.0, 480.0).child(stack.build(&k))
    }

    for explicit_fill in [false, true] {
        let mut rt = Runtime::new(
            BoundedApp { nav: NavigationStackState::new("step1"), explicit_fill },
            bounded_view,
            (420.0, 480.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);

        let (rect, _) = rt.presented("bounded-nav").expect("bounded-nav rect");
        assert_near(rect[2], 420.0, "default NavigationStack fills parent width");
        assert_near(rect[3], 480.0, "default NavigationStack fills parent height");
    }
}

#[test]
fn fit_content_inside_dialog_fit_grows_and_shrinks_across_steps() {
    let mut rt = Runtime::new(
        DialogWizard { nav: NavigationStackState::new(WizardStep::Confirm) },
        wizard_view,
        (800.0, 700.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let (header_rect, _) = rt.presented("header").expect("dialog header");
    let (bar_rect, _) = rt.presented("wizard-nav-bar").expect("nav bar");
    let (nav_s1, _) = rt.presented("wizard-nav").expect("nav at step 1");
    let (panel_s1, _) = rt.presented("wizard-dialog").expect("dialog panel at step 1");

    let expected_nav_s1 = bar_rect[3] + 80.0;
    let expected_nav_s2 = bar_rect[3] + 260.0;
    let expected_panel_s1 = header_rect[3] + expected_nav_s1;
    let expected_panel_s2 = header_rect[3] + expected_nav_s2;

    assert!(nav_s1[3] > 0.0, "fit_content inside Dialog::fit must have non-zero height");
    assert_near(nav_s1[3], expected_nav_s1, "step 1 nav intrinsic height");
    assert_near(panel_s1[3], expected_panel_s1, "step 1 Dialog::fit panel height");

    // Push taller step 2: both stack and Dialog::fit panel spring smoothly in lockstep.
    rt.click("wizard-next");
    rt.frame(0.05);
    let (nav_mid_grow, _) = rt.presented("wizard-nav").expect("nav mid-grow");
    let (panel_mid_grow, _) = rt.presented("wizard-dialog").expect("dialog panel mid-grow");
    assert!(
        nav_mid_grow[3] > expected_nav_s1 + 5.0 && nav_mid_grow[3] < expected_nav_s2 - 5.0,
        "nav height springs mid-push: expected between {expected_nav_s1} and {expected_nav_s2}, got {}",
        nav_mid_grow[3]
    );
    assert!(
        panel_mid_grow[3] > expected_panel_s1 + 5.0 && panel_mid_grow[3] < expected_panel_s2 - 5.0,
        "Dialog::fit panel springs mid-push: expected between {expected_panel_s1} and {expected_panel_s2}, got {}",
        panel_mid_grow[3]
    );
    assert!(
        ((panel_mid_grow[3] - header_rect[3]) - nav_mid_grow[3]).abs() < 1.0,
        "nav and Dialog::fit panel spring in lockstep: panel body {} vs nav {}",
        panel_mid_grow[3] - header_rect[3],
        nav_mid_grow[3]
    );

    rt.update(|s, tx| {
        assert!(s.nav.poll(tx.clock() + 10.0));
    });
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let (nav_s2, _) = rt.presented("wizard-nav").expect("nav at step 2");
    let (panel_s2, _) = rt.presented("wizard-dialog").expect("dialog panel at step 2");
    assert_near(nav_s2[3], expected_nav_s2, "step 2 nav intrinsic height");
    assert_near(panel_s2[3], expected_panel_s2, "step 2 Dialog::fit panel height");

    // Pop back to shorter step 1: departing layer stays pinned while container springs back.
    rt.click("wizard-nav-back");
    rt.frame(0.05);
    let (nav_mid_shrink, _) = rt.presented("wizard-nav").expect("nav mid-shrink");
    let (panel_mid_shrink, _) = rt.presented("wizard-dialog").expect("dialog panel mid-shrink");
    assert!(
        nav_mid_shrink[3] > expected_nav_s1 + 5.0 && nav_mid_shrink[3] < expected_nav_s2 - 5.0,
        "nav height springs mid-pop: expected between {expected_nav_s1} and {expected_nav_s2}, got {}",
        nav_mid_shrink[3]
    );
    assert!(
        panel_mid_shrink[3] > expected_panel_s1 + 5.0 && panel_mid_shrink[3] < expected_panel_s2 - 5.0,
        "Dialog::fit panel springs mid-pop: expected between {expected_panel_s1} and {expected_panel_s2}, got {}",
        panel_mid_shrink[3]
    );
    assert!(
        rt.presented("wizard-nav-departing-page-details").is_some(),
        "departing step 2 remains mounted and pinned during pop slide"
    );

    rt.update(|s, tx| {
        assert!(s.nav.poll(tx.clock() + 10.0));
    });
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let (nav_back, _) = rt.presented("wizard-nav").expect("nav popped back to step 1");
    let (panel_back, _) = rt.presented("wizard-dialog").expect("dialog panel popped back");
    assert_near(nav_back[3], expected_nav_s1, "popped nav returns to step 1 height");
    assert_near(panel_back[3], expected_panel_s1, "popped Dialog::fit panel returns to step 1 height");
}

#[test]
fn fit_content_inside_dialog_fit_reduced_motion_lands_in_one_commit() {
    let mut rt = Runtime::new(
        DialogWizard { nav: NavigationStackState::new(WizardStep::Confirm) },
        wizard_view,
        (800.0, 700.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(true);
    settle(&mut rt);

    let (header_rect, _) = rt.presented("header").expect("dialog header");
    let (bar_rect, _) = rt.presented("wizard-nav-bar").expect("nav bar");
    let expected_panel_s1 = header_rect[3] + bar_rect[3] + 80.0;
    let expected_panel_s2 = header_rect[3] + bar_rect[3] + 260.0;

    rt.click("wizard-next");
    assert_eq!(rt.state.nav.entries(), &[WizardStep::Confirm, WizardStep::Details]);
    let (panel_after_push, _) = rt.presented("wizard-dialog").expect("panel after reduced push");
    assert_near(panel_after_push[3], expected_panel_s2, "reduced motion push lands in one commit");

    rt.click("wizard-nav-back");
    assert_eq!(rt.state.nav.entries(), &[WizardStep::Confirm]);
    assert!(rt.state.nav.phase().is_idle());
    let (panel_after_pop, _) = rt.presented("wizard-dialog").expect("panel after reduced pop");
    assert_near(panel_after_pop[3], expected_panel_s1, "reduced motion pop lands in one commit");
}

#[test]
fn fit_content_inside_popover_sizes_to_each_step() {
    struct PopApp {
        nav: NavigationStackState<WizardStep>,
    }
    fn pop_view(s: &PopApp, cx: &mut Cx<PopApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let stack = NavigationStack::new("pop-nav", &s.nav)
            .with_cx(cx)
            .fit_content()
            .page(|step| match step {
                WizardStep::Confirm => NavigationPage::new("step1", "Step 1", el().w_full().h(72.0)),
                WizardStep::Details => NavigationPage::new("step2", "Step 2", el().w_full().h(200.0)),
            })
            .bind(|s: &mut PopApp| &mut s.nav)
            .build(&k);
        let trigger = Button::new("Open").build(&k).key("pop-open");
        let anchored = Popover::new("pop")
            .trigger(trigger)
            .open(true)
            .width(300.0)
            .padding(0.0)
            .child(stack)
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(anchored), layer)
    }

    let mut rt = Runtime::new(
        PopApp { nav: NavigationStackState::new(WizardStep::Confirm) },
        pop_view,
        (600.0, 600.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let (bar_rect, _) = rt.presented("pop-nav-bar").expect("popover nav bar");
    let (pop_s1, _) = rt.presented("pop-content").expect("popover surface at step 1");
    assert_near(pop_s1[3], bar_rect[3] + 72.0, "popover fits step 1 intrinsic height");

    rt.update(|s, tx| {
        drop(s.nav.push_at(WizardStep::Details, tx.clock()));
        s.nav.settle();
    });
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let (pop_s2, _) = rt.presented("pop-content").expect("popover surface at step 2");
    assert_near(pop_s2[3], bar_rect[3] + 200.0, "popover grows to step 2 intrinsic height");

    rt.update(|s, tx| {
        drop(s.nav.pop_at(tx.clock()));
        s.nav.settle();
    });
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    let (pop_back, _) = rt.presented("pop-content").expect("popover surface back at step 1");
    assert_near(pop_back[3], bar_rect[3] + 72.0, "popover shrinks back to step 1 height");
}