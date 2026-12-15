use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rune_a11y::{
    Action, ActionData, Affine, AriaCurrent, CustomAction, Live, Node, NodeId, Rect, Role,
    ScrollUnit, Toggled, TreeId, TreeInfo, TreeUpdate,
};

use crate::a11y::android::throttle::SCROLL_SYNC_INTERVAL;
use crate::a11y::ios::{
    IosAdapter, IosFrame, IosNotification, IosTraits, IosTreeState,
    UI_ACCESSIBILITY_SCROLL_DIRECTION_DOWN, UI_ACCESSIBILITY_SCROLL_DIRECTION_LEFT,
    UI_ACCESSIBILITY_SCROLL_DIRECTION_NEXT, UI_ACCESSIBILITY_SCROLL_DIRECTION_PREVIOUS,
    UI_ACCESSIBILITY_SCROLL_DIRECTION_RIGHT, UI_ACCESSIBILITY_SCROLL_DIRECTION_UP,
    scroll_direction_to_action, traits_for_node,
};
use crate::a11y::tree::{ANNOUNCER, ROOT};
use crate::{El, Env, Link, Runtime, TouchPhase, col, el, text};

fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
    Rect {
        x0: x,
        y0: y,
        x1: x + w,
        y1: y + h,
    }
}

fn full_update(nodes: Vec<(NodeId, Node)>, focus: NodeId) -> TreeUpdate {
    TreeUpdate {
        nodes,
        tree: Some(TreeInfo::new(ROOT)),
        tree_id: TreeId::ROOT,
        focus,
        kind: rune_a11y::UpdateKind::Full,
    }
}

fn root_node(children: Vec<NodeId>, scale: f64) -> Node {
    let mut n = Node::new(Role::Window);
    n.set_transform(Affine::scale(scale));
    n.set_bounds(rect(0.0, 0.0, 393.0, 852.0));
    n.set_children(children);
    n
}

fn counting_waker() -> (crate::Waker, Arc<AtomicUsize>) {
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    (
        Arc::new(move || {
            w.fetch_add(1, Ordering::Relaxed);
        }),
        wakes,
    )
}

#[test]
fn role_to_traits_mapping_covers_voiceover_and_control_roles() {
    let cases: &[(Role, IosTraits)] = &[
        (Role::Button, IosTraits::BUTTON),
        (Role::DefaultButton, IosTraits::BUTTON),
        (Role::CheckBox, IosTraits::BUTTON),
        (Role::Switch, IosTraits::BUTTON),
        (Role::RadioButton, IosTraits::BUTTON),
        (Role::Tab, IosTraits::BUTTON),
        (Role::ListBoxOption, IosTraits::BUTTON),
        (Role::MenuItem, IosTraits::BUTTON),
        (Role::Link, IosTraits::LINK),
        (Role::Image, IosTraits::IMAGE),
        (Role::Canvas, IosTraits::IMAGE),
        (Role::SvgRoot, IosTraits::IMAGE),
        (Role::Heading, IosTraits::HEADER),
        (Role::ColumnHeader, IosTraits::HEADER),
        (Role::RowHeader, IosTraits::HEADER),
        (Role::Label, IosTraits::STATIC_TEXT),
        (Role::SearchInput, IosTraits::TEXT_ENTRY.union(IosTraits::SEARCH_FIELD)),
        (Role::TabList, IosTraits::TAB_BAR),
        (
            Role::ProgressIndicator,
            IosTraits::STATIC_TEXT.union(IosTraits::UPDATES_FREQUENTLY),
        ),
        (
            Role::Meter,
            IosTraits::STATIC_TEXT.union(IosTraits::UPDATES_FREQUENTLY),
        ),
        (Role::Terminal, IosTraits::ALLOWS_DIRECT_INTERACTION),
    ];

    for &(role, expected) in cases {
        let node = Node::new(role);
        assert_eq!(traits_for_node(&node), expected, "role {role:?}");
    }

    // Selected, current, busy, adjustable, and disabled modifiers.
    let mut slider = Node::new(Role::Slider);
    slider.add_action(Action::Increment);
    slider.add_action(Action::Decrement);
    assert!(traits_for_node(&slider).contains(IosTraits::ADJUSTABLE));

    slider.set_disabled();
    let disabled_slider = traits_for_node(&slider);
    assert!(disabled_slider.contains(IosTraits::NOT_ENABLED));
    assert!(!disabled_slider.contains(IosTraits::ADJUSTABLE));

    let mut current_link = Node::new(Role::Link);
    current_link.set_aria_current(AriaCurrent::Page);
    let link_traits = traits_for_node(&current_link);
    assert!(link_traits.contains(IosTraits::LINK));
    assert!(link_traits.contains(IosTraits::SELECTED));

    let mut busy_status = Node::new(Role::Status);
    busy_status.set_busy();
    let busy_traits = traits_for_node(&busy_status);
    assert!(busy_traits.contains(IosTraits::STATIC_TEXT));
    assert!(busy_traits.contains(IosTraits::UPDATES_FREQUENTLY));

    assert!(IosTraits::NONE.is_empty());
    assert!(!IosTraits::BUTTON.is_empty());

    // Switch uses value ("on"/"off") without duplicating SELECTED; CheckBox adds SELECTED.
    let mut sw = Node::new(Role::Switch);
    sw.set_toggled(Toggled::True);
    assert!(!traits_for_node(&sw).contains(IosTraits::SELECTED));

    let mut cb = Node::new(Role::CheckBox);
    cb.set_toggled(Toggled::True);
    assert!(traits_for_node(&cb).contains(IosTraits::SELECTED));
}

#[test]
fn scroll_direction_mapping_handles_all_uikit_directions_and_axes() {
    assert_eq!(
        scroll_direction_to_action(UI_ACCESSIBILITY_SCROLL_DIRECTION_UP, true, false),
        Some(Action::ScrollDown)
    );
    assert_eq!(
        scroll_direction_to_action(UI_ACCESSIBILITY_SCROLL_DIRECTION_DOWN, true, false),
        Some(Action::ScrollUp)
    );
    assert_eq!(
        scroll_direction_to_action(UI_ACCESSIBILITY_SCROLL_DIRECTION_LEFT, false, true),
        Some(Action::ScrollRight)
    );
    assert_eq!(
        scroll_direction_to_action(UI_ACCESSIBILITY_SCROLL_DIRECTION_RIGHT, false, true),
        Some(Action::ScrollLeft)
    );
    assert_eq!(
        scroll_direction_to_action(UI_ACCESSIBILITY_SCROLL_DIRECTION_LEFT, true, false),
        None
    );
    assert_eq!(
        scroll_direction_to_action(UI_ACCESSIBILITY_SCROLL_DIRECTION_UP, false, true),
        None
    );
    assert_eq!(
        scroll_direction_to_action(UI_ACCESSIBILITY_SCROLL_DIRECTION_NEXT, true, true),
        Some(Action::ScrollDown)
    );
    assert_eq!(
        scroll_direction_to_action(UI_ACCESSIBILITY_SCROLL_DIRECTION_NEXT, false, true),
        Some(Action::ScrollRight)
    );
    assert_eq!(
        scroll_direction_to_action(UI_ACCESSIBILITY_SCROLL_DIRECTION_PREVIOUS, true, true),
        Some(Action::ScrollUp)
    );
    assert_eq!(
        scroll_direction_to_action(UI_ACCESSIBILITY_SCROLL_DIRECTION_PREVIOUS, false, true),
        Some(Action::ScrollLeft)
    );
    assert_eq!(scroll_direction_to_action(99, true, true), None);
}

#[test]
fn frame_conversion_skips_root_scale_applies_scroll_transform_and_clips_offscreen() {
    let scroller_id = NodeId(10);
    let visible_id = NodeId(11);
    let partial_id = NodeId(12);
    let offscreen_id = NodeId(13);
    let focused_offscreen_id = NodeId(14);

    let mut scroller = Node::new(Role::ScrollView);
    scroller.set_bounds(rect(0.0, 100.0, 300.0, 200.0));
    scroller.set_transform(Affine::translate((0.0, -50.0)));
    scroller.set_clips_children();
    scroller.add_action(Action::ScrollUp);
    scroller.add_action(Action::ScrollDown);
    scroller.set_children(vec![visible_id, partial_id, offscreen_id, focused_offscreen_id]);

    // Content y = 160..200 -> translated by -50 -> y = 110..150 (fully inside 100..300)
    let mut visible = Node::new(Role::Button);
    visible.set_label("Visible");
    visible.set_bounds(rect(16.0, 160.0, 120.0, 40.0));
    visible.add_action(Action::Click);

    // Content y = 120..180 -> translated by -50 -> y = 70..130 -> clipped to 100..130 (h = 30)
    let mut partial = Node::new(Role::Button);
    partial.set_label("Partial");
    partial.set_bounds(rect(16.0, 120.0, 120.0, 60.0));
    partial.add_action(Action::Click);

    // Content y = 0..40 -> translated by -50 -> y = -50..-10 (outside 100..300 -> omitted)
    let mut offscreen = Node::new(Role::Button);
    offscreen.set_label("Offscreen");
    offscreen.set_bounds(rect(16.0, 0.0, 120.0, 40.0));
    offscreen.add_action(Action::Click);

    // Focused offscreen node stays reachable, clamped to clip viewport.
    let mut focused_off = Node::new(Role::Button);
    focused_off.set_label("FocusedOff");
    focused_off.set_bounds(rect(16.0, 500.0, 120.0, 40.0));
    focused_off.add_action(Action::Click);
    focused_off.add_action(Action::Focus);

    let mut tree = IosTreeState::default();
    let update = full_update(
        vec![
            (ROOT, root_node(vec![scroller_id], 3.0)),
            (scroller_id, scroller),
            (visible_id, visible),
            (partial_id, partial),
            (offscreen_id, offscreen),
            (focused_offscreen_id, focused_off),
        ],
        focused_offscreen_id,
    );
    let outcome = tree.apply_update(&update);
    assert!(outcome.changed);

    let labels: Vec<_> = tree
        .elements()
        .iter()
        .filter_map(|e| e.label.as_deref())
        .collect();
    assert_eq!(labels, vec!["Visible", "Partial", "FocusedOff"]);

    // Verify logical point coordinates (3.0x root scale NOT multiplied into points).
    let vis_el = tree.element_by_node(visible_id).expect("visible present");
    assert_eq!(vis_el.frame, IosFrame::new(16.0, 110.0, 120.0, 40.0));
    assert_eq!(vis_el.scroll_container, Some(scroller_id));
    assert_eq!(vis_el.scroll_axes, (true, false));

    let part_el = tree.element_by_node(partial_id).expect("partial present");
    assert_eq!(part_el.frame, IosFrame::new(16.0, 100.0, 120.0, 30.0));

    let screen = vis_el.frame.to_screen_rect((10.0, 59.0));
    assert_eq!(screen, IosFrame::new(26.0, 169.0, 120.0, 40.0));
}

#[test]
fn password_input_never_leaks_value_and_voice_control_labels_stay_clean() {
    let pw_id = NodeId(20);
    let search_id = NodeId(21);
    let heading_id = NodeId(22);

    let mut pw = Node::new(Role::PasswordInput);
    pw.set_label("Password");
    pw.set_value("hunter2");
    pw.set_placeholder("Enter password");
    pw.set_bounds(rect(20.0, 20.0, 200.0, 44.0));
    pw.add_action(Action::Focus);
    pw.add_action(Action::Click);

    let mut search = Node::new(Role::SearchInput);
    search.set_label("Search messages");
    search.set_placeholder("Type a query");
    search.set_description("Filters the inbox");
    search.set_bounds(rect(20.0, 80.0, 200.0, 44.0));
    search.add_action(Action::Focus);

    let mut heading = Node::new(Role::Heading);
    heading.set_label("Settings");
    heading.set_level(1);
    heading.set_bounds(rect(20.0, 140.0, 200.0, 32.0));

    let mut tree = IosTreeState::default();
    tree.apply_update(&full_update(
        vec![
            (ROOT, root_node(vec![pw_id, search_id, heading_id], 2.0)),
            (pw_id, pw),
            (search_id, search),
            (heading_id, heading),
        ],
        ROOT,
    ));

    let pw_el = tree.element_by_node(pw_id).expect("password element");
    assert_eq!(pw_el.label.as_deref(), Some("Password"));
    assert_eq!(pw_el.value, None, "password value must never be exposed");
    assert_eq!(pw_el.hint.as_deref(), Some("Enter password"));
    assert_eq!(pw_el.user_input_labels, vec!["Password"]);
    assert!(pw_el.activatable);

    let search_el = tree.element_by_node(search_id).expect("search element");
    assert!(search_el.traits.contains(IosTraits::SEARCH_FIELD));
    assert_eq!(
        search_el.hint.as_deref(),
        Some("Filters the inbox. Type a query")
    );
    assert_eq!(search_el.user_input_labels, vec!["Search messages"]);

    let heading_el = tree.element_by_node(heading_id).expect("heading element");
    assert!(heading_el.traits.contains(IosTraits::HEADER));
    assert_eq!(heading_el.label.as_deref(), Some("Settings"));
    assert_eq!(heading_el.user_input_labels, vec!["Settings"]);

    // Explicitly labelled Label keeps label + value separate; TextInput keeps value even when equal to label.
    let lbl_id = NodeId(23);
    let inp_id = NodeId(24);
    let mut lbl = Node::new(Role::Label);
    lbl.set_label("Connection");
    lbl.set_value("Online");
    lbl.set_bounds(rect(0.0, 0.0, 120.0, 20.0));
    let mut inp = Node::new(Role::TextInput);
    inp.set_label("Name");
    inp.set_value("Name");
    inp.add_action(Action::Focus);
    inp.set_bounds(rect(0.0, 30.0, 120.0, 36.0));
    tree.apply_update(&full_update(
        vec![
            (ROOT, root_node(vec![lbl_id, inp_id], 2.0)),
            (lbl_id, lbl),
            (inp_id, inp),
        ],
        ROOT,
    ));
    let lbl_el = tree.element_by_node(lbl_id).expect("labeled label");
    assert_eq!(lbl_el.label.as_deref(), Some("Connection"));
    assert_eq!(lbl_el.value.as_deref(), Some("Online"));
    let inp_el = tree.element_by_node(inp_id).expect("text input");
    assert_eq!(inp_el.label.as_deref(), Some("Name"));
    assert_eq!(inp_el.value.as_deref(), Some("Name"));
}

#[test]
fn runtime_switch_slider_custom_actions_and_inline_links_work_end_to_end() {
    #[derive(Default)]
    struct AppState {
        on: bool,
        volume: i32,
        archived: bool,
        link_clicked: bool,
    }

    fn view(s: &AppState, _cx: &mut crate::Cx<AppState>) -> El {
        let knob = el().key("knob").size(20.0, 20.0);
        let sw = el()
            .key("lights")
            .role("switch")
            .label("Lights")
            .checked(s.on)
            .focusable(true)
            .size(50.0, 30.0)
            .on_press(|s: &mut AppState| s.on = !s.on)
            .child(knob);

        let slider = el()
            .key("volume")
            .role("slider")
            .label("Volume")
            .range_value(f64::from(s.volume), 0.0, 100.0)
            .range_step(5.0)
            .focusable(true)
            .size(200.0, 32.0)
            .on_step(|s: &mut AppState, d: i32, _| s.volume = (s.volume + d * 5).clamp(0, 100));

        let card = el()
            .key("msg")
            .role("button")
            .label("Message from Alice")
            .focusable(true)
            .size(200.0, 44.0)
            .on_press(|_: &mut AppState| {})
            .a11y_action("archive", "Archive", |s: &mut AppState, _| s.archived = true);

        let rich = text("Visit Docs")
            .link(Link::new(6..10, "docs"))
            .on_link(|s: &mut AppState, _id, _| s.link_clicked = true);

        let para = text("Read the Guide now").key("intro").role("paragraph").link(Link::new(9..14, "guide"))
            .on_link(|s: &mut AppState, _id, _| s.link_clicked = true).a11y_action("next", "Next page", |s: &mut AppState, _| s.archived = true);

        col()
            .size(393.0, 852.0)
            .gap(12.0)
            .child(text(if s.on { "Lights on" } else { "Lights off" }))
            .child(sw)
            .child(slider)
            .child(card)
            .child(rich)
            .child(para)
    }

    let (waker, wakes) = counting_waker();
    let mut rt = Runtime::new(
        AppState {
            on: false,
            volume: 50,
            archived: false,
            link_clicked: false,
        },
        view,
        (393.0, 852.0),
        Env::new(true, 3.0),
    );
    rt.frame(0.0);

    let mut adapter = IosAdapter::new(waker);
    let init = adapter.sync_immediate(rt.core_mut(), "Demo");
    assert!(init.changed);
    assert!(adapter.is_active());

    // Decorative `knob` inside `lights` switch must not leak as a standalone element.
    assert!(
        adapter
            .elements()
            .iter()
            .all(|e| e.identifier.as_deref() != Some("knob")),
        "decorative knob inside switch must be omitted"
    );

    // 1. Switch activation toggles state and updates value from "off" to "on".
    let sw_el = adapter
        .elements()
        .iter()
        .find(|e| e.identifier.as_deref() == Some("lights"))
        .expect("switch element")
        .clone();
    assert_eq!(sw_el.label.as_deref(), Some("Lights"));
    assert_eq!(sw_el.value.as_deref(), Some("off"));
    assert!(sw_el.traits.contains(IosTraits::BUTTON));
    assert!(sw_el.activatable);

    let activate_req = adapter
        .activate_action(sw_el.node_id)
        .expect("switch supports activate");
    adapter.queue_action(activate_req);
    assert!(wakes.load(Ordering::Relaxed) >= 1);
    assert!(adapter.receive(rt.core_mut(), "Demo"));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.on);

    let after_toggle = adapter.sync_on_frame(rt.core_mut(), crate::time::now());
    assert!(after_toggle.changed);
    assert!(after_toggle.notifications.iter().any(|n| matches!(
        n,
        IosNotification::LayoutChanged { focus: None }
    )));
    let sw_after = adapter
        .elements()
        .iter()
        .find(|e| e.identifier.as_deref() == Some("lights"))
        .expect("switch after toggle");
    assert_eq!(sw_after.value.as_deref(), Some("on"));

    // 2. Slider increment / decrement via accessibilityIncrement / accessibilityDecrement.
    let slider_el = adapter
        .elements()
        .iter()
        .find(|e| e.identifier.as_deref() == Some("volume"))
        .expect("slider element")
        .clone();
    assert!(slider_el.traits.contains(IosTraits::ADJUSTABLE));
    assert!(slider_el.adjustable);
    assert_eq!(slider_el.value.as_deref(), Some("50"));

    adapter.queue_action(
        adapter
            .increment_action(slider_el.node_id)
            .expect("slider increment"),
    );
    assert!(adapter.receive(rt.core_mut(), "Demo"));
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.volume, 55);

    adapter.queue_action(
        adapter
            .decrement_action(slider_el.node_id)
            .expect("slider decrement"),
    );
    assert!(adapter.receive(rt.core_mut(), "Demo"));
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.volume, 50);

    // 3. Custom action exposed and dispatched via VoiceOver Actions rotor.
    let card_el = adapter
        .elements()
        .iter()
        .find(|e| e.identifier.as_deref() == Some("msg"))
        .expect("card element")
        .clone();
    assert_eq!(card_el.custom_actions.len(), 1);
    assert_eq!(card_el.custom_actions[0].name, "Archive");
    let custom_req = adapter
        .custom_action(card_el.node_id, card_el.custom_actions[0].id)
        .expect("custom action request");
    adapter.queue_action(custom_req);
    assert!(adapter.receive(rt.core_mut(), "Demo"));
    rt.frame(4.0 / 60.0);
    assert!(rt.state.archived);

    // 4. Inline link inside rich text is exposed as a LINK element and activates cleanly.
    let link_el = adapter
        .elements()
        .iter()
        .find(|e| e.role == Role::Link)
        .expect("inline link element")
        .clone();
    assert!(link_el.traits.contains(IosTraits::LINK));
    assert_eq!(link_el.label.as_deref(), Some("Docs"));
    let link_req = adapter
        .activate_action(link_el.node_id)
        .expect("link activate");
    adapter.queue_action(link_req);
    assert!(adapter.receive(rt.core_mut(), "Demo"));
    rt.frame(5.0 / 60.0);
    assert!(rt.state.link_clicked);

    // 5. Paragraph with inline link keeps full prose, STATIC_TEXT, custom actions, and its link.
    let p_idx = adapter.elements().iter().position(|e| e.identifier.as_deref() == Some("intro")).expect("paragraph");
    let p_el = &adapter.elements()[p_idx];
    assert_eq!((p_el.role, p_el.label.as_deref()), (Role::Paragraph, Some("Read the Guide now")));
    assert!(p_el.traits.contains(IosTraits::STATIC_TEXT));
    assert_eq!(p_el.custom_actions.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), vec!["Next page"]);
    assert_eq!((adapter.elements()[p_idx + 1].role, adapter.elements()[p_idx + 1].label.as_deref()), (Role::Link, Some("Guide")));
}

#[test]
fn announcements_repeat_cleanly_and_live_regions_do_not_announce_on_initial_attach() {
    let status_id = NodeId(30);
    let mut tree = IosTreeState::default();

    // Initial full tree: pre-existing status text and stale announcer must NOT fire announcements.
    let mut status = Node::new(Role::Status);
    status.set_label("Ready");
    status.set_live(Live::Polite);
    status.set_bounds(rect(0.0, 0.0, 100.0, 20.0));

    let mut announcer = Node::new(Role::Status);
    announcer.set_label("Stale");
    announcer.set_live(Live::Polite);

    let init = tree.apply_update(&full_update(
        vec![
            (ROOT, root_node(vec![status_id, ANNOUNCER], 2.0)),
            (status_id, status),
            (ANNOUNCER, announcer),
        ],
        ROOT,
    ));
    assert!(
        init.notifications.is_empty(),
        "initial attach must not fire stale announcements"
    );
    assert!(
        tree.element_by_node(ANNOUNCER).is_none(),
        "ANNOUNCER must never appear in accessibilityElements"
    );

    // 1. Announcer says "Saved".
    let mut a1 = Node::new(Role::Status);
    a1.set_label("Saved");
    a1.set_live(Live::Polite);
    let u1 = tree.apply_update(&TreeUpdate {
        nodes: vec![(ANNOUNCER, a1)],
        tree: None,
        tree_id: TreeId::ROOT,
        focus: ROOT, kind: rune_a11y::UpdateKind::Incremental,
    });
    assert_eq!(
        u1.notifications,
        vec![IosNotification::Announcement("Saved".into())]
    );

    // 2. Identical repeat uses Rune's alternating `\u{200B}` suffix -> still announces clean "Saved".
    let mut a2 = Node::new(Role::Status);
    a2.set_label("Saved\u{200B}");
    a2.set_live(Live::Polite);
    let u2 = tree.apply_update(&TreeUpdate {
        nodes: vec![(ANNOUNCER, a2)],
        tree: None,
        tree_id: TreeId::ROOT,
        focus: ROOT, kind: rune_a11y::UpdateKind::Incremental,
    });
    assert_eq!(
        u2.notifications,
        vec![IosNotification::Announcement("Saved".into())]
    );

    // 3. Unchanged repeat emits nothing.
    let u3 = tree.apply_update(&TreeUpdate {
        nodes: vec![],
        tree: None,
        tree_id: TreeId::ROOT,
        focus: ROOT, kind: rune_a11y::UpdateKind::Incremental,
    });
    assert!(u3.notifications.is_empty());

    // 4. Element live region text change announces its updated words.
    let mut status2 = Node::new(Role::Status);
    status2.set_label("3 errors found");
    status2.set_live(Live::Assertive);
    status2.set_bounds(rect(0.0, 0.0, 100.0, 20.0));
    let u4 = tree.apply_update(&TreeUpdate {
        nodes: vec![(status_id, status2)],
        tree: None,
        tree_id: TreeId::ROOT,
        focus: ROOT, kind: rune_a11y::UpdateKind::Incremental,
    });
    assert!(
        u4.notifications
            .contains(&IosNotification::Announcement("3 errors found".into()))
    );
}

#[test]
fn modal_open_close_posts_screen_changed_and_focus_move_posts_layout_changed_with_target() {
    let btn1 = NodeId(40);
    let btn2 = NodeId(41);
    let dialog_id = NodeId(42);
    let close_id = NodeId(43);

    let mut b1 = Node::new(Role::Button);
    b1.set_label("One");
    b1.add_action(Action::Focus);
    b1.add_action(Action::Click);
    b1.set_bounds(rect(10.0, 10.0, 80.0, 44.0));

    let mut b2 = Node::new(Role::Button);
    b2.set_label("Two");
    b2.add_action(Action::Focus);
    b2.add_action(Action::Click);
    b2.set_bounds(rect(10.0, 60.0, 80.0, 44.0));

    let mut tree = IosTreeState::default();
    tree.apply_update(&full_update(
        vec![
            (ROOT, root_node(vec![btn1, btn2], 2.0)),
            (btn1, b1.clone()),
            (btn2, b2.clone()),
        ],
        btn1,
    ));
    assert!(!tree.has_modal());

    // Moving focus from btn1 -> btn2 emits LayoutChanged targeting btn2.
    let moved = tree.apply_update(&TreeUpdate {
        nodes: vec![],
        tree: None,
        tree_id: TreeId::ROOT,
        focus: btn2, kind: rune_a11y::UpdateKind::Incremental,
    });
    assert_eq!(
        moved.notifications,
        vec![IosNotification::LayoutChanged { focus: Some(btn2) }]
    );

    // Opening a modal dialog emits ScreenChanged targeting close_id.
    let mut dialog = Node::new(Role::Dialog);
    dialog.set_modal();
    dialog.set_children(vec![close_id]);
    let mut close = Node::new(Role::Button);
    close.set_label("Close");
    close.add_action(Action::Click);
    close.add_action(Action::Focus);
    close.set_bounds(rect(50.0, 100.0, 100.0, 44.0));

    let opened = tree.apply_update(&full_update(
        vec![
            (ROOT, root_node(vec![dialog_id], 2.0)),
            (dialog_id, dialog),
            (close_id, close),
        ],
        close_id,
    ));
    assert!(tree.has_modal());
    assert!(tree.element_by_node(close_id).expect("close button").in_modal);
    assert_eq!(
        opened.notifications,
        vec![IosNotification::ScreenChanged {
            focus: Some(close_id),
        }]
    );

    // Closing the modal emits ScreenChanged returning to btn2.
    let closed = tree.apply_update(&full_update(
        vec![
            (ROOT, root_node(vec![btn1, btn2], 2.0)),
            (btn1, b1),
            (btn2, b2),
        ],
        btn2,
    ));
    assert!(!tree.has_modal());
    assert_eq!(
        closed.notifications,
        vec![IosNotification::ScreenChanged { focus: Some(btn2) }]
    );
}

#[test]
fn scroll_actions_and_focus_requests_route_to_enclosing_scroll_view() {
    let scroller_id = NodeId(50);
    let item_id = NodeId(51);

    let mut scroller = Node::new(Role::ScrollView);
    scroller.set_bounds(rect(0.0, 0.0, 300.0, 400.0));
    scroller.add_action(Action::ScrollUp);
    scroller.add_action(Action::ScrollDown);
    scroller.set_children(vec![item_id]);

    let mut item = Node::new(Role::Button);
    item.set_label("Row 1");
    item.set_bounds(rect(0.0, 0.0, 300.0, 44.0));
    item.add_action(Action::Focus);
    item.add_action(Action::Click);
    item.add_action(Action::ScrollIntoView);

    let mut tree = IosTreeState::default();
    tree.apply_update(&full_update(
        vec![
            (ROOT, root_node(vec![scroller_id], 2.0)),
            (scroller_id, scroller),
            (item_id, item),
        ],
        ROOT,
    ));

    // Focus requests include ScrollIntoView + Focus.
    let focus_reqs = tree.focus_requests(item_id);
    assert_eq!(focus_reqs.len(), 2);
    assert_eq!(focus_reqs[0].action, Action::ScrollIntoView);
    assert_eq!(focus_reqs[1].action, Action::Focus);

    // Three-finger swipe up on either the item or the container scrolls the ScrollView down by page.
    for target in [Some(item_id), None] {
        let req = tree
            .scroll_request(target, UI_ACCESSIBILITY_SCROLL_DIRECTION_UP)
            .expect("scroll request");
        assert_eq!(req.target_node, scroller_id);
        assert_eq!(req.action, Action::ScrollDown);
        assert_eq!(req.data, Some(ActionData::ScrollUnit(ScrollUnit::Page)));
    }
}

#[test]
fn scroll_throttle_paces_updates_during_active_scroll_and_flushes_on_wake() {
    #[derive(Default)]
    struct ScrollState {
        rows: usize,
    }

    fn view(s: &ScrollState, _cx: &mut crate::Cx<ScrollState>) -> El {
        let mut list = col().w(300.0).gap(8.0);
        for i in 0..s.rows {
            list = list.child(
                el().key(format!("row-{i}"))
                    .role("button")
                    .label(format!("Row {i}"))
                    .size(280.0, 60.0)
                    .focusable(true)
                    .on_press(|_: &mut ScrollState| {}),
            );
        }
        col().key("scroller")
            .size(300.0, 200.0)
            .scroll(crate::ScrollSpec::default())
            .child(list)
    }

    let (waker, _) = counting_waker();
    let mut rt = Runtime::new(
        ScrollState { rows: 20 },
        view,
        (300.0, 200.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);

    let mut adapter = IosAdapter::new(waker);
    let init = adapter.sync_immediate(rt.core_mut(), "List");
    assert!(init.changed);

    assert!(!adapter.has_modal());
    let first_row_id = adapter
        .elements()
        .iter()
        .find(|e| e.identifier.as_deref() == Some("row-0"))
        .expect("row-0 present")
        .node_id;
    assert!(!adapter.focus_actions(first_row_id).is_empty());
    let page_scroll = adapter
        .scroll_action(Some(first_row_id), UI_ACCESSIBILITY_SCROLL_DIRECTION_UP)
        .expect("three-finger scroll action");
    assert_eq!(page_scroll.action, Action::ScrollDown);

    // Settings-refresh signal wakes and drains cleanly without panicking.
    adapter.request_settings_refresh();
    let _ = adapter.receive(rt.core_mut(), "List");

    // Start an iOS touch-scroll drag so `a11y_scroll_active()` becomes true.
    rt.touch(1, TouchPhase::Started, 150.0, 160.0, 0.0);
    rt.frame(1.0 / 60.0);
    rt.touch(1, TouchPhase::Moved, 150.0, 90.0, 0.016);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.core().a11y_scroll_active(),
        "scroll viewport should report active touch-scroll motion"
    );

    let t0 = crate::time::now();
    // First scroll frame enters Cooldown and syncs immediately.
    let s1 = adapter.sync_on_frame(rt.core_mut(), t0);
    assert!(s1.wake_after.is_none());

    // Second scroll frame 16 ms later is held inside the 100 ms cooldown and schedules a wake.
    rt.touch(1, TouchPhase::Moved, 150.0, 40.0, 0.032);
    rt.frame(1.0 / 60.0);
    let s2 = adapter.sync_on_frame(rt.core_mut(), t0 + Duration::from_millis(16));
    let (attempt, delay) = s2.wake_after.expect("held scroll sync must schedule wake");
    assert!(delay <= SCROLL_SYNC_INTERVAL && delay > Duration::ZERO);

    // Firing the wake at t0 + 100 ms flushes the held update.
    let s3 = adapter.sync_on_wake(rt.core_mut(), attempt, t0 + SCROLL_SYNC_INTERVAL);
    assert!(s3.wake_after.is_none());

    // Resetting throttle and deactivating clears active state and cached elements.
    adapter.reset_throttle();
    adapter.deactivate();
    assert!(!adapter.is_active());
    assert!(adapter.elements().is_empty());
}

#[test]
fn disabled_controls_and_progress_percentages_convert_accurately() {
    let cb_id = NodeId(60);
    let prog_id = NodeId(61);
    let dis_btn_id = NodeId(62);
    let expand_id = NodeId(63);

    let mut cb = Node::new(Role::CheckBox);
    cb.set_label("Accept terms");
    cb.set_toggled(Toggled::Mixed);
    cb.add_action(Action::Click);
    cb.set_bounds(rect(0.0, 0.0, 200.0, 44.0));

    let mut prog = Node::new(Role::ProgressIndicator);
    prog.set_label("Upload");
    prog.set_numeric_value(3.0);
    prog.set_min_numeric_value(0.0);
    prog.set_max_numeric_value(4.0);
    prog.set_bounds(rect(0.0, 50.0, 200.0, 20.0));

    let mut dis_btn = Node::new(Role::Button);
    dis_btn.set_label("Submit");
    dis_btn.set_disabled();
    dis_btn.add_action(Action::Click);
    dis_btn.add_action(Action::CustomAction);
    dis_btn.set_custom_actions(vec![CustomAction {
        id: 7,
        description: "Delete".into(),
    }]);
    dis_btn.set_bounds(rect(0.0, 80.0, 120.0, 44.0));

    let mut exp = Node::new(Role::Button);
    exp.set_label("Details");
    exp.set_expanded(false);
    exp.add_action(Action::Expand);
    exp.set_bounds(rect(0.0, 130.0, 120.0, 44.0));

    let mut tree = IosTreeState::default();
    tree.apply_update(&full_update(
        vec![
            (ROOT, root_node(vec![cb_id, prog_id, dis_btn_id, expand_id], 2.0)),
            (cb_id, cb),
            (prog_id, prog),
            (dis_btn_id, dis_btn),
            (expand_id, exp),
        ],
        ROOT,
    ));

    let cb_el = tree.element_by_node(cb_id).expect("checkbox");
    assert_eq!(cb_el.value.as_deref(), Some("mixed"));
    assert!(!cb_el.traits.contains(IosTraits::SELECTED));

    let prog_el = tree.element_by_node(prog_id).expect("progress");
    assert_eq!(prog_el.value.as_deref(), Some("75%"));
    assert!(prog_el.traits.contains(IosTraits::UPDATES_FREQUENTLY));

    let dis_el = tree.element_by_node(dis_btn_id).expect("disabled button");
    assert!(dis_el.traits.contains(IosTraits::NOT_ENABLED));
    assert!(!dis_el.activatable);
    assert!(dis_el.custom_actions.is_empty());
    assert!(tree.activate_request(dis_btn_id).is_none());
    assert!(tree.custom_action_request(dis_btn_id, 7).is_none());

    let exp_el = tree.element_by_node(expand_id).expect("expandable");
    assert_eq!(exp_el.value.as_deref(), Some("collapsed"));
    assert!(exp_el.activatable);
    assert_eq!(
        tree.activate_request(expand_id).map(|r| r.action),
        Some(Action::Expand)
    );
}

#[test]
fn checked_enum_maps_through_runtime_into_ios_element_values() {
    fn view(_: &(), _cx: &mut crate::Cx<()>) -> El {
        col()
            .size(300.0, 300.0)
            .child(
                el().key("cb")
                    .role("checkbox")
                    .label("Remember me")
                    .checked(true)
                    .size(150.0, 44.0)
                    .on_press(|_: &mut ()| {}),
            )
            .child(
                el().key("tab")
                    .role("tab")
                    .label("Overview")
                    .checked(true)
                    .size(120.0, 44.0)
                    .on_press(|_: &mut ()| {}),
            )
    }

    let (waker, _) = counting_waker();
    let mut rt = Runtime::new((), view, (300.0, 300.0), Env::new(true, 2.0));
    rt.frame(0.0);

    let mut adapter = IosAdapter::new(waker);
    adapter.sync_immediate(rt.core_mut(), "Checks");

    let cb = adapter
        .elements()
        .iter()
        .find(|e| e.identifier.as_deref() == Some("cb"))
        .expect("checkbox");
    assert_eq!(cb.value.as_deref(), Some("checked"));
    assert!(cb.traits.contains(IosTraits::SELECTED));

    let tab = adapter
        .elements()
        .iter()
        .find(|e| e.identifier.as_deref() == Some("tab"))
        .expect("tab");
    assert!(tab.traits.contains(IosTraits::BUTTON));
    assert!(tab.traits.contains(IosTraits::SELECTED));
}

#[test]
fn settings_refresh_propagates_increased_contrast_and_reduced_transparency() {
    use crate::platform::preferences::test_overrides;

    let (waker, wakes) = counting_waker();
    let mut rt = Runtime::new((), |_: &(), _| el().size(200.0, 100.0), (200.0, 100.0), Env::new(true, 2.0));
    rt.frame(0.0);

    let mut adapter = IosAdapter::new(waker);
    let _c_guard = test_overrides::set_contrast(None, true);
    let _t_guard = test_overrides::set_reduced_transparency(true);
    let _b_guard = test_overrides::set_bold_text(true);
    let _s_guard = test_overrides::set_button_shapes(true);
    let _d_guard = test_overrides::set_differentiate_without_color(true);
    let _i_guard = test_overrides::set_invert_colors(true);

    adapter.request_settings_refresh();
    assert!(wakes.load(Ordering::SeqCst) >= 1);
    let queued = adapter.receive(rt.core_mut(), "Settings");
    assert!(queued);
    assert!(rt.core().system_increased_contrast());
    assert!(rt.core().host.system_reduced_transparency());
    assert!(rt.core().bold_text());
    assert!(rt.core().button_shapes());
    assert!(rt.core().differentiate_without_color());
    assert!(rt.core().invert_colors());

    rt.frame(0.0);
    let _c_off = test_overrides::set_contrast(None, false);
    let _t_off = test_overrides::set_reduced_transparency(false);
    let _b_off = test_overrides::set_bold_text(false);
    let _s_off = test_overrides::set_button_shapes(false);
    let _d_off = test_overrides::set_differentiate_without_color(false);
    let _i_off = test_overrides::set_invert_colors(false);
    adapter.request_settings_refresh();
    assert!(adapter.receive(rt.core_mut(), "Settings"));
    assert!(!rt.core().system_increased_contrast());
    assert!(!rt.core().host.system_reduced_transparency());
    assert!(!rt.core().bold_text());
    assert!(!rt.core().button_shapes());
    assert!(!rt.core().differentiate_without_color());
    assert!(!rt.core().invert_colors());
}