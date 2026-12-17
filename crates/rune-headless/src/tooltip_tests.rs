use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, text};

use super::*;
use crate::Button;

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

fn effects(fx: rune::machine::Effects<TooltipEffect>) -> Vec<TooltipEffect> {
    fx.into_iter().collect()
}

#[test]
fn tooltip_state_open_delay_cancel_and_warm_skip_window() {
    let mut st = TooltipState::tooltip();
    assert!(!st.is_open());
    assert_eq!(st.phase(), TooltipPhase::Closed);
    assert_eq!(st.next_due(), None);

    // Enter schedules open after 0.6s.
    assert_eq!(
        effects(st.step(TooltipEvent::TriggerEnter { now: 1.0 })),
        vec![TooltipEffect::WakeAt(1.6)]
    );
    assert!(!st.is_open());
    assert_eq!(st.next_due(), Some(1.6));

    // Leaving before deadline cancels without emitting Closed.
    assert_eq!(effects(st.step(TooltipEvent::TriggerLeave { now: 1.3 })), vec![]);
    assert_eq!(st.phase(), TooltipPhase::Closed);
    assert_eq!(effects(st.step(TooltipEvent::Tick { now: 2.0 })), vec![]);
    assert!(!st.is_open());

    // Enter again, tick before deadline does nothing, tick at deadline opens.
    assert_eq!(
        effects(st.step(TooltipEvent::TriggerEnter { now: 2.0 })),
        vec![TooltipEffect::WakeAt(2.6)]
    );
    assert_eq!(effects(st.step(TooltipEvent::Tick { now: 2.5 })), vec![]);
    assert_eq!(
        effects(st.step(TooltipEvent::Tick { now: 2.6 })),
        vec![TooltipEffect::Opened]
    );
    assert!(st.is_open());
    assert_eq!(st.phase(), TooltipPhase::Open);

    // Leave closes immediately (close_delay = 0.0) and records last_closed.
    assert_eq!(
        effects(st.step(TooltipEvent::TriggerLeave { now: 3.0 })),
        vec![TooltipEffect::Closed]
    );
    assert!(!st.is_open());
    assert_eq!(st.last_closed(), Some(3.0));

    // Re-entering within skip_delay (0.3s) opens immediately.
    assert_eq!(
        effects(st.step(TooltipEvent::TriggerEnter { now: 3.2 })),
        vec![TooltipEffect::Opened]
    );
    assert!(st.is_open());
    assert_eq!(
        effects(st.step(TooltipEvent::TriggerLeave { now: 3.5 })),
        vec![TooltipEffect::Closed]
    );

    // Re-entering after skip_delay waits the full open_delay again.
    assert_eq!(
        effects(st.step(TooltipEvent::TriggerEnter { now: 4.0 })),
        vec![TooltipEffect::WakeAt(4.6)]
    );
    assert!(!st.is_open());
}

#[test]
fn tooltip_state_focus_blur_escape_and_press() {
    let mut st = TooltipState::tooltip();

    // Keyboard focus opens immediately when open_on_focus is true.
    assert_eq!(effects(st.step(TooltipEvent::Focus { now: 1.0 })), vec![TooltipEffect::Opened]);
    assert!(st.is_open());

    // Hovering while focused then leaving trigger keeps it open due to focus.
    assert_eq!(effects(st.step(TooltipEvent::TriggerEnter { now: 1.1 })), vec![]);
    assert_eq!(effects(st.step(TooltipEvent::TriggerLeave { now: 1.2 })), vec![]);
    assert!(st.is_open());

    // Blur closes once pointer is no longer over trigger.
    assert_eq!(effects(st.step(TooltipEvent::Blur { now: 1.5 })), vec![TooltipEffect::Closed]);
    assert!(!st.is_open());

    // Escape dismisses immediately from Open and clears warm skip memory.
    assert_eq!(effects(st.step(TooltipEvent::Focus { now: 2.0 })), vec![TooltipEffect::Opened]);
    assert_eq!(effects(st.step(TooltipEvent::Escape { now: 2.1 })), vec![TooltipEffect::Closed]);
    assert!(!st.is_open());
    assert_eq!(st.last_closed(), None);

    // Re-entering right after Escape still waits full open_delay.
    assert_eq!(
        effects(st.step(TooltipEvent::TriggerEnter { now: 2.15 })),
        vec![TooltipEffect::WakeAt(2.75)]
    );
    // Escape while Opening cancels without emitting Closed.
    assert_eq!(effects(st.step(TooltipEvent::Escape { now: 2.2 })), vec![]);
    assert_eq!(st.phase(), TooltipPhase::Closed);

    // Press dismisses tooltip preset, ignored on hover_card preset.
    assert_eq!(effects(st.step(TooltipEvent::Focus { now: 3.0 })), vec![TooltipEffect::Opened]);
    assert_eq!(effects(st.step(TooltipEvent::Press { now: 3.1 })), vec![TooltipEffect::Closed]);
    assert!(!st.is_open());
}

#[test]
fn hover_card_state_bridges_gap_via_close_delay_and_content_hover() {
    let mut st = TooltipState::hover_card();

    // Hover card does not open on focus by default.
    assert_eq!(effects(st.step(TooltipEvent::Focus { now: 0.5 })), vec![]);
    assert!(!st.is_open());

    // Open via hover + tick (0.3s delay).
    assert_eq!(
        effects(st.step(TooltipEvent::TriggerEnter { now: 1.0 })),
        vec![TooltipEffect::WakeAt(1.3)]
    );
    assert_eq!(
        effects(st.step(TooltipEvent::Tick { now: 1.3 })),
        vec![TooltipEffect::Opened]
    );
    assert!(st.is_open());

    // Pressing trigger does not dismiss hover card preset.
    assert_eq!(effects(st.step(TooltipEvent::Press { now: 1.4 })), vec![]);
    assert!(st.is_open());

    // Leave trigger starts 0.2s Closing window; surface stays mounted (is_open() == true).
    assert_eq!(
        effects(st.step(TooltipEvent::TriggerLeave { now: 2.0 })),
        vec![TooltipEffect::WakeAt(2.2)]
    );
    assert_eq!(st.phase(), TooltipPhase::Closing { due: 2.2 });
    assert!(st.is_open());

    // Enter card before close_delay cancels closing without duplicate Opened/Closed.
    assert_eq!(effects(st.step(TooltipEvent::ContentEnter { now: 2.1 })), vec![]);
    assert_eq!(st.phase(), TooltipPhase::Open);
    assert_eq!(effects(st.step(TooltipEvent::Tick { now: 2.5 })), vec![]);
    assert!(st.is_open());

    // Leave card starts Closing again, tick emits Closed.
    assert_eq!(
        effects(st.step(TooltipEvent::ContentLeave { now: 3.0 })),
        vec![TooltipEffect::WakeAt(3.2)]
    );
    assert_eq!(
        effects(st.step(TooltipEvent::Tick { now: 3.2 })),
        vec![TooltipEffect::Closed]
    );
    assert!(!st.is_open());
    assert_eq!(st.phase(), TooltipPhase::Closed);

    // Non-interactive state ignores ContentEnter.
    let mut non_interactive = TooltipState::new(0.0, 0.2).interactive(false);
    assert_eq!(
        effects(non_interactive.step(TooltipEvent::TriggerEnter { now: 0.0 })),
        vec![TooltipEffect::Opened]
    );
    assert_eq!(
        effects(non_interactive.step(TooltipEvent::TriggerLeave { now: 1.0 })),
        vec![TooltipEffect::WakeAt(1.2)]
    );
    assert_eq!(effects(non_interactive.step(TooltipEvent::ContentEnter { now: 1.05 })), vec![]);
    assert_eq!(non_interactive.phase(), TooltipPhase::Closing { due: 1.2 });
}

#[test]
fn tooltip_state_sanitizes_non_finite_and_negative_inputs() {
    let mut st = TooltipState::new(f64::NAN, -5.0).skip_delay(f64::INFINITY);
    // Non-finite event timestamps are ignored.
    assert_eq!(effects(st.step(TooltipEvent::TriggerEnter { now: f64::NAN })), vec![]);
    assert!(!st.is_open());
    // Negative / NaN delays clamp to 0.0 (immediate open and close).
    assert_eq!(
        effects(st.step(TooltipEvent::TriggerEnter { now: 1.0 })),
        vec![TooltipEffect::Opened]
    );
    assert_eq!(
        effects(st.step(TooltipEvent::TriggerLeave { now: 1.5 })),
        vec![TooltipEffect::Closed]
    );
    st.reset();
    assert_eq!(st.last_closed(), None);
}

#[test]
fn headless_tooltip_builder_wires_role_description_describedby_hover_and_escape() {
    #[derive(Default)]
    struct App {
        open: bool,
        use_describedby: bool,
        hovered: bool,
        focused: bool,
        escapes: usize,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let mut tip = Tooltip::new("save-tip")
            .trigger(
                Button::new(text("Save").size(80.0, 28.0))
                    .label("Save")
                    .build()
                    .key("save-btn"),
            )
            .open(s.open)
            .placement(Placement::Top)
            .gap(6.0)
            .label("Saves changes to disk")
            .on_trigger_hover(|s: &mut App, over, _| s.hovered = over)
            .on_trigger_focus(|s: &mut App, focused, _| s.focused = focused)
            .on_escape(|s: &mut App, _| {
                s.escapes += 1;
                s.open = false;
            })
            .content_with(|| col().size(140.0, 24.0).child(text("Saves changes to disk").a11y_hidden()));
        if s.use_describedby {
            tip = tip.describe_trigger(false).described_by(true);
        }
        let trigger = tip.build(&mut layer);
        crate::root(col().padding(80.0).child(trigger), layer)
    }

    let mut rt = Runtime::new(App::default(), view, (400.0, 300.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert!(find_a11y(&rt.accessibility_json(), "save-tip-tooltip").is_none());

    // Hover trigger invokes on_trigger_hover.
    let r = find_el(&rt, "save-btn").target;
    rt.pointer_move(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.hovered);

    // Tab focus invokes on_trigger_focus.
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.focused);

    // Open mounts tooltip with role="tooltip", name, and trigger description.
    rt.update(|s, _| s.open = true);
    settle(&mut rt);
    let tree = rt.accessibility_json();
    let tip_node = find_a11y(&tree, "save-tip-tooltip").expect("tooltip node");
    assert_eq!(tip_node["role"], "tooltip");
    assert_eq!(tip_node["name"], "Saves changes to disk");
    assert_eq!(find_a11y(&tree, "save-btn").expect("trigger")["description"], "Saves changes to disk");

    // Opt-in described_by resolves trigger description from the tooltip node.
    rt.update(|s, _| s.use_describedby = true);
    settle(&mut rt);
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "save-btn").expect("trigger")["description"], "Saves changes to disk");

    // Escape dismisses via on_escape.
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    settle(&mut rt);
    assert!(!rt.state.open && rt.state.escapes == 1);
}

#[test]
fn headless_hover_card_builder_roles_hover_and_escape() {
    #[derive(Default)]
    struct App {
        open: bool,
        role: Option<&'static str>,
        label: Option<&'static str>,
        card_hovered: bool,
        escapes: usize,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let mut card = HoverCard::new("preview")
            .trigger(text("readme.md").size(100.0, 24.0).key("trig"))
            .open(s.open)
            .placement(Placement::BottomStart)
            .gap(8.0)
            .on_hover(|s: &mut App, over| s.card_hovered = over)
            .on_escape(|s: &mut App, _| {
                s.escapes += 1;
                s.open = false;
            })
            .content_with(|| col().size(180.0, 80.0).child(text("Preview body")));
        if let Some(r) = s.role {
            card = card.role(r);
        }
        if let Some(l) = s.label {
            card = card.label(l);
        }
        let trigger = card.build(&mut layer);
        crate::root(col().padding(40.0).child(trigger), layer)
    }

    let mut rt = Runtime::new(
        App { open: true, ..Default::default() },
        view,
        (500.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Default role is "group", unnamed.
    let tree = rt.accessibility_json();
    let card_node = find_a11y(&tree, "preview-card").expect("card node");
    assert_eq!(card_node["role"], "group");
    assert!(card_node["name"].is_null());

    // Blank role & label fall back to default group / unnamed.
    rt.update(|s, _| {
        s.role = Some("   ");
        s.label = Some("   ");
    });
    settle(&mut rt);
    let tree = rt.accessibility_json();
    let card_node = find_a11y(&tree, "preview-card").expect("card node");
    assert_eq!(card_node["role"], "group");
    assert!(card_node["name"].is_null());

    // Explicit role and label propagate.
    rt.update(|s, _| {
        s.role = Some("dialog");
        s.label = Some("File preview");
    });
    settle(&mut rt);
    let tree = rt.accessibility_json();
    let card_node = find_a11y(&tree, "preview-card").expect("card node");
    assert_eq!(card_node["role"], "dialog");
    assert_eq!(card_node["name"], "File preview");

    // Hovering card surface fires on_hover.
    let cr = find_el(&rt, "preview-card").target;
    rt.pointer_move(cr[0] + cr[2] * 0.5, cr[1] + cr[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.card_hovered);

    // Escape closes card.
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    settle(&mut rt);
    assert!(!rt.state.open && rt.state.escapes == 1);
}

#[test]
fn tooltip_and_hover_card_key_helpers_match_canonical_format() {
    assert_eq!(tooltip_key("save"), "save-tooltip");
    assert_eq!(hover_card_key("user"), "user-card");
}

#[test]
fn headless_popover_and_hover_card_boundary_confines_placement_and_defaults_to_unbounded() {
    struct App {
        boundary: Option<&'static str>,
        clear_after: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let mut pop = crate::Popover::new("hp")
            .trigger(rune::el().size(80.0, 30.0))
            .open(true)
            .content(col().size(220.0, 40.0));
        let mut card = HoverCard::new("hhc")
            .trigger(rune::el().size(80.0, 30.0))
            .open(true)
            .content(col().size(220.0, 40.0));
        // Set boundary before placement/gap to verify order independence.
        if let Some(b) = s.boundary {
            pop = pop.boundary(b);
            card = card.boundary(b);
        }
        if s.clear_after {
            pop = pop.boundary("");
            card = card.boundary("");
        }
        let pop_trigger = pop.placement(Placement::RightStart).gap(8.0).build(&mut layer);
        let card_trigger = card.placement(Placement::RightStart).gap(8.0).build(&mut layer);
        let pane = rune::el()
            .key("pane")
            .absolute(100.0, 0.0)
            .size(400.0, 600.0)
            .child(rune::el().absolute(300.0, 80.0).w(80.0).child(pop_trigger))
            .child(rune::el().absolute(300.0, 200.0).w(80.0).child(card_trigger));
        let drawer = rune::el().key("drawer").absolute(500.0, 0.0).size(300.0, 600.0);
        crate::root(rune::el().size(800.0, 600.0).child(pane).child(drawer), layer)
    }

    let mut rt = Runtime::new(
        App { boundary: None, clear_after: false },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    let pop_unbounded = find_el(&rt, "hp-content").target;
    let card_unbounded = find_el(&rt, "hhc-card").target;
    assert!(pop_unbounded[0] >= 480.0, "unbounded headless Popover: {pop_unbounded:?}");
    assert!(card_unbounded[0] >= 480.0, "unbounded headless HoverCard: {card_unbounded:?}");

    rt.update(|s, _| s.boundary = Some("pane"));
    settle(&mut rt);
    let pop_bounded = find_el(&rt, "hp-content").target;
    let card_bounded = find_el(&rt, "hhc-card").target;
    assert!(
        pop_bounded[0] >= 108.0 - 0.5 && pop_bounded[0] + pop_bounded[2] <= 400.0,
        "bounded headless Popover should flip left inside pane, got {pop_bounded:?}"
    );
    assert!(
        card_bounded[0] >= 108.0 - 0.5 && card_bounded[0] + card_bounded[2] <= 400.0,
        "bounded headless HoverCard should flip left inside pane, got {card_bounded:?}"
    );

    rt.update(|s, _| s.clear_after = true);
    settle(&mut rt);
    assert_eq!(find_el(&rt, "hp-content").target, pop_unbounded);
    assert_eq!(find_el(&rt, "hhc-card").target, card_unbounded);
}

#[test]
fn tooltip_and_hover_card_anchor_rect_anchor_key_and_build_overlay() {
    #[derive(Clone, Copy)]
    struct S {
        open: bool,
        use_key: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut layer = Vec::new();
        let mut tip = Tooltip::new("ht")
            .open(s.open)
            .placement(Placement::BottomStart)
            .gap(4.0)
            .content(col().size(80.0, 24.0));
        let mut card = HoverCard::new("hh")
            .open(s.open)
            .placement(Placement::RightStart)
            .gap(6.0)
            .content(col().size(90.0, 30.0));
        if s.use_key {
            tip = tip.anchor_rect([120.0, 80.0, 20.0, 10.0]).anchor_key("ext");
            card = card.anchor_rect([120.0, 80.0, 20.0, 10.0]).anchor_key("ext");
        } else {
            tip = tip.anchor_key("ext").anchor_rect([120.0, 80.0, 20.0, 10.0]);
            card = card.anchor_key("ext").anchor_rect([120.0, 80.0, 20.0, 10.0]);
        }
        tip.build_overlay(&mut layer);
        card.build_overlay(&mut layer);
        crate::root(
            rune::el().size(400.0, 300.0).child(rune::el().key("ext").absolute(30.0, 40.0).size(50.0, 20.0)),
            layer,
        )
    }

    let mut rt = Runtime::new(S { open: false, use_key: false }, view, (400.0, 300.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert!(rt.elements().iter().all(|e| e.key.as_deref() != Some("ht-tooltip")));
    assert!(rt.elements().iter().all(|e| e.key.as_deref() != Some("hh-card")));

    rt.update(|s, _| s.open = true);
    settle(&mut rt);
    assert_eq!(find_el(&rt, "ht-tooltip").target, [120.0, 94.0, 80.0, 24.0]);
    assert_eq!(find_el(&rt, "hh-card").target, [146.0, 80.0, 90.0, 30.0]);

    rt.update(|s, _| s.use_key = true);
    settle(&mut rt);
    assert_eq!(find_el(&rt, "ht-tooltip").target, [30.0, 64.0, 80.0, 24.0]);
    assert_eq!(find_el(&rt, "hh-card").target, [86.0, 40.0, 90.0, 30.0]);
}

#[test]
fn tooltip_state_overflowing_deadline_completes_immediately_and_tick_recovers() {
    let mut st = TooltipState::new(f64::MAX, f64::MAX);
    assert_eq!(effects(st.step(TooltipEvent::TriggerEnter { now: f64::MAX })), vec![TooltipEffect::Opened]);
    assert_eq!(st.phase(), TooltipPhase::Open);

    assert_eq!(effects(st.step(TooltipEvent::TriggerLeave { now: f64::MAX })), vec![TooltipEffect::Closed]);
    assert_eq!(st.phase(), TooltipPhase::Closed);

    st.phase = TooltipPhase::Opening { due: f64::INFINITY };
    assert_eq!(effects(st.step(TooltipEvent::Tick { now: 0.0 })), vec![TooltipEffect::Opened]);
    assert_eq!(st.phase(), TooltipPhase::Open);

    st.phase = TooltipPhase::Closing { due: f64::NAN };
    assert_eq!(effects(st.step(TooltipEvent::Tick { now: 0.0 })), vec![TooltipEffect::Closed]);
    assert_eq!(st.phase(), TooltipPhase::Closed);
}
