use super::*;
use crate::{Key, KeyEvent, Mods, PhysicalKeyCode};

fn plain_input<'a>(key_code: u16, chars: Option<&'a str>) -> MacKeyInput<'a> {
    MacKeyInput {
        key_code,
        mods: MacModifierFlags::default(),
        characters: chars,
        characters_ignoring_modifiers: chars,
        pressed: true,
        repeat: false,
    }
}

#[test]
fn translates_navigation_activation_escape_and_typeahead_keys() {
    // Arrow keys report PUA characters (U+F700..U+F703) from AppKit; they must decode cleanly
    // with no bogus text payload.
    let down = translate_mac_key(plain_input(0x7D, Some("\u{F701}")));
    assert_eq!(down.physical, Some(PhysicalKeyCode::ArrowDown));
    assert_eq!(
        down.logical,
        Some(KeyEvent {
            key: Key::Down,
            mods: Mods::default()
        })
    );
    assert_eq!(down.text, None);

    let up = translate_mac_key(plain_input(0x7E, Some("\u{F700}")));
    assert_eq!(up.physical, Some(PhysicalKeyCode::ArrowUp));
    assert_eq!(up.logical.as_ref().map(|e| &e.key), Some(&Key::Up));

    let left = translate_mac_key(plain_input(0x7B, Some("\u{F702}")));
    let right = translate_mac_key(plain_input(0x7C, Some("\u{F703}")));
    assert_eq!(left.logical.as_ref().map(|e| &e.key), Some(&Key::Left));
    assert_eq!(right.logical.as_ref().map(|e| &e.key), Some(&Key::Right));

    // Enter / NumpadEnter / Space activation & Escape dismissal.
    let enter = translate_mac_key(plain_input(0x24, Some("\r")));
    assert_eq!(enter.physical, Some(PhysicalKeyCode::Enter));
    assert_eq!(enter.logical.as_ref().map(|e| &e.key), Some(&Key::Enter));
    assert_eq!(enter.text, None);

    let kp_enter = translate_mac_key(plain_input(0x4C, Some("\u{0003}")));
    assert_eq!(kp_enter.physical, Some(PhysicalKeyCode::NumpadEnter));
    assert_eq!(kp_enter.logical.as_ref().map(|e| &e.key), Some(&Key::Enter));

    let space = translate_mac_key(plain_input(0x31, Some(" ")));
    assert_eq!(space.physical, Some(PhysicalKeyCode::Space));
    assert_eq!(
        space.logical.as_ref().map(|e| &e.key),
        Some(&Key::Text(" ".into()))
    );
    assert_eq!(space.text.as_deref(), Some(" "));

    let esc = translate_mac_key(plain_input(MAC_KEYCODE_ESCAPE, Some("\u{001B}")));
    assert_eq!(esc.physical, Some(PhysicalKeyCode::Escape));
    assert_eq!(esc.logical.as_ref().map(|e| &e.key), Some(&Key::Escape));
    assert_eq!(esc.text, None);

    // Backspace / ForwardDelete / Tab / Home / End / PageUp / PageDown.
    assert_eq!(
        translate_mac_key(plain_input(0x33, Some("\u{007F}")))
            .logical
            .as_ref()
            .map(|e| &e.key),
        Some(&Key::Backspace)
    );
    assert_eq!(
        translate_mac_key(plain_input(0x75, Some("\u{F728}")))
            .logical
            .as_ref()
            .map(|e| &e.key),
        Some(&Key::Delete)
    );
    assert_eq!(
        translate_mac_key(plain_input(0x30, Some("\t")))
            .logical
            .as_ref()
            .map(|e| &e.key),
        Some(&Key::Tab)
    );
    assert_eq!(
        translate_mac_key(plain_input(0x73, Some("\u{F729}")))
            .logical
            .as_ref()
            .map(|e| &e.key),
        Some(&Key::Home)
    );
    assert_eq!(
        translate_mac_key(plain_input(0x77, Some("\u{F72B}")))
            .logical
            .as_ref()
            .map(|e| &e.key),
        Some(&Key::End)
    );

    // Typeahead / text input with Shift and Option accents; key-up drops text payload.
    let shifted_a = translate_mac_key(MacKeyInput {
        key_code: 0x00,
        mods: MacModifierFlags {
            shift: true,
            caps_lock: true,
            ..Default::default()
        },
        characters: Some("A"),
        characters_ignoring_modifiers: Some("a"),
        pressed: true,
        repeat: false,
    });
    assert_eq!(shifted_a.physical, Some(PhysicalKeyCode::KeyA));
    assert_eq!(
        shifted_a.logical.as_ref().map(|e| &e.key),
        Some(&Key::Text("A".into()))
    );
    assert_eq!(shifted_a.text.as_deref(), Some("A"));
    assert!(shifted_a.consumed_mods.shift);
    assert!(shifted_a.modifier_state.caps_lock());

    let key_up = translate_mac_key(MacKeyInput {
        key_code: 0x00,
        mods: MacModifierFlags::default(),
        characters: Some("a"),
        characters_ignoring_modifiers: Some("a"),
        pressed: false,
        repeat: false,
    });
    assert_eq!(key_up.text, None);
    assert_eq!(
        key_up.logical.as_ref().map(|e| &e.key),
        Some(&Key::Text("a".into()))
    );
}

#[test]
fn editing_cmd_chords_route_to_popup_while_app_chords_pass_through() {
    let mut focus = MacPopupKeyFocus::default();
    let p1 = PopupId::from_raw(1);
    assert_eq!(
        focus.on_panel_shown(p1, false, true, true),
        vec![(p1, true)]
    );

    let cmd_v = MacKeyInput {
        key_code: 0x09,
        mods: MacModifierFlags {
            command: true,
            ..Default::default()
        },
        characters: Some("v"),
        characters_ignoring_modifiers: Some("v"),
        pressed: true,
        repeat: false,
    };
    let routed = focus
        .route_key(cmd_v)
        .expect("Cmd+V must route to focused popup text input");
    assert_eq!(routed.target, p1);
    assert!(routed.consume_event);
    assert_eq!(
        routed.translated.logical.as_ref().map(|e| &e.key),
        Some(&Key::Command('v'))
    );

    let cmd_q = MacKeyInput {
        key_code: 0x0C,
        mods: MacModifierFlags {
            command: true,
            ..Default::default()
        },
        characters: Some("q"),
        characters_ignoring_modifiers: Some("q"),
        pressed: true,
        repeat: false,
    };
    assert!(
        focus.route_key(cmd_q).is_none(),
        "Cmd+Q must pass through to AppKit"
    );
    let cmd_h = MacKeyInput {
        key_code: 0x04,
        mods: MacModifierFlags {
            command: true,
            ..Default::default()
        },
        characters: Some("h"),
        characters_ignoring_modifiers: Some("h"),
        pressed: true,
        repeat: false,
    };
    assert!(focus.route_key(cmd_h).is_none());
}

#[test]
fn nested_grabbed_stack_and_ungrabbed_click_to_focus_manage_focus_without_key_window() {
    let mut focus = MacPopupKeyFocus::default();
    let root = PopupId::from_raw(10);
    let submenu = PopupId::from_raw(11);
    let tooltip = PopupId::from_raw(12);

    // Passive tooltip never steals focus.
    assert!(focus.on_panel_shown(tooltip, true, true, true).is_empty());
    assert_eq!(focus.focused(), None);

    // Grabbed root menu takes virtual focus on show.
    assert_eq!(
        focus.on_panel_shown(root, false, true, true),
        vec![(root, true)]
    );
    assert_eq!(focus.focused(), Some(root));

    // Nested grabbed submenu takes virtual focus and blurs parent popup.
    assert_eq!(
        focus.on_panel_shown(submenu, false, true, true),
        vec![(root, false), (submenu, true)]
    );
    assert_eq!(focus.focused(), Some(submenu));

    // Arrow key routes to submenu.
    let routed = focus
        .route_key(plain_input(0x7D, Some("\u{F701}")))
        .expect("arrow down routed");
    assert_eq!(routed.target, submenu);

    // Closing submenu transfers focus back to root (omitting redundant blur on closed submenu).
    assert_eq!(focus.on_panel_closed(submenu), vec![(root, true)]);
    assert_eq!(focus.focused(), Some(root));

    // Closing root leaves focus None (no redundant blur on closing root so parent restore fires).
    assert!(focus.on_panel_closed(root).is_empty());
    assert_eq!(focus.focused(), None);

    // Ungrabbed interactive popover: no auto-focus on show, but Escape still dismisses it, and
    // clicking inside gives it virtual focus for typeahead/text input without key-window steal.
    let popover = PopupId::from_raw(20);
    assert!(focus.on_panel_shown(popover, false, false, true).is_empty());
    assert!(focus.route_key(plain_input(0x00, Some("a"))).is_none());
    let esc = focus
        .route_key(plain_input(MAC_KEYCODE_ESCAPE, Some("\u{001B}")))
        .expect("Escape dismisses ungrabbed popover");
    assert_eq!(esc.target, popover);

    assert_eq!(focus.on_panel_pointer_down(popover), vec![(popover, true)]);
    let typed = focus
        .route_key(plain_input(0x00, Some("a")))
        .expect("typeahead routes after click inside popover");
    assert_eq!(typed.target, popover);
    assert_eq!(typed.translated.text.as_deref(), Some("a"));

    // Modifiers route to focused popover while active.
    let mod_update = focus.route_modifiers(MacModifierFlags {
        shift: true,
        ..Default::default()
    });
    assert_eq!(
        mod_update,
        Some((
            popover,
            Mods {
                shift: true,
                ..Mods::default()
            },
            KeyModifierState::default()
        ))
    );

    // Clicking outside or deactivating parent clears focus cleanly.
    assert_eq!(focus.on_outside_pointer_press(), vec![(popover, false)]);
    assert_eq!(focus.focused(), None);
    assert!(focus.route_key(plain_input(0x00, Some("a"))).is_none());

    assert_eq!(focus.on_panel_pointer_down(popover), vec![(popover, true)]);
    assert_eq!(focus.on_parent_deactivated(), vec![(popover, false)]);
    assert_eq!(focus.focused(), None);
}
#[test]
fn mac_keyboard_routes_arrows_enter_space_typeahead_and_escape_through_popup_host() {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    use crate::popup::host::{BackendEvent, BackendKeyEvent, BackendOpenRequest, PopupBackend, PresentOutcome};
    use crate::popup::{
        PopupAction, PopupActionSender, PopupAnchorRect, PopupDismissReason, PopupFallbackReason,
        PopupGrabPolicy, PopupHost, PopupInputKind, PopupNotification, PopupPlacement, PopupSpec,
    };
    use crate::runtime::RuntimeCore;
    use crate::{Cx, El, WindowHandle, col, el, text};

    struct SimpleMock {
        events: Rc<RefCell<VecDeque<BackendEvent>>>,
    }

    impl PopupBackend for SimpleMock {
        fn is_supported(&self, _: Option<&WindowHandle>, _: f32) -> bool {
            true
        }
        fn needs_runtime(&self) -> bool {
            true
        }
        fn attach_parent(&mut self, _: &WindowHandle) {}
        fn release_serial_guard(&mut self) {}
        fn set_waker(&mut self, _: Option<&WindowHandle>, _: Option<Rc<dyn Fn()>>) {}
        fn peek_input_serial(&self, _: Option<&WindowHandle>) -> Option<(u32, u32, PopupInputKind)> {
            None
        }
        fn latest_input_serial(
            &mut self,
            _: Option<&WindowHandle>,
        ) -> Option<(u32, u32, PopupInputKind)> {
            None
        }
        fn open(
            &mut self,
            _: Option<&WindowHandle>,
            req: BackendOpenRequest<'_>,
        ) -> Result<bool, PopupFallbackReason> {
            Ok(req.grab.is_some())
        }
        fn commit_configured(
            &mut self,
            _: PopupId,
            _: u32,
            _: PopupAnchorRect,
            _: f32,
            _: Option<&mut RuntimeCore>,
        ) -> Result<PresentOutcome, PopupFallbackReason> {
            Ok(PresentOutcome::Presented)
        }
        fn present_frame(
            &mut self,
            _: PopupId,
            _: PopupAnchorRect,
            _: f32,
            _: Option<&mut RuntimeCore>,
        ) -> Result<PresentOutcome, PopupFallbackReason> {
            Ok(PresentOutcome::Presented)
        }
        fn reposition(
            &mut self,
            _: Option<&WindowHandle>,
            _: PopupId,
            _: &PopupPlacement,
            _: f32,
            _: u32,
        ) -> Result<(), PopupFallbackReason> {
            Ok(())
        }
        fn set_buffer_scale(&mut self, _: PopupId, _: f32) -> Result<(), PopupFallbackReason> {
            Ok(())
        }
        fn destroy(&mut self, _: PopupId) {}
        fn drain_events(&mut self) -> Vec<BackendEvent> {
            self.events.borrow_mut().drain(..).collect()
        }
        fn shutdown(&mut self) {}
    }

    struct FilterMenu {
        selected: usize,
        query: String,
        sender: PopupActionSender,
    }

    fn view(s: &FilterMenu, _: &mut Cx<FilterMenu>) -> El {
        el().key("mac-popup-menu")
            .size(200.0, 120.0)
            .focusable(true)
            .autofocus()
            .on_key(|st: &mut FilterMenu, ev, _| match &ev.key {
                Key::Down => {
                    st.selected = (st.selected + 1) % 3;
                    true
                }
                Key::Up => {
                    st.selected = (st.selected + 2) % 3;
                    true
                }
                Key::Enter => {
                    st.sender
                        .emit_with("enter", format!("{}:{}", st.selected, st.query));
                    true
                }
                Key::Text(t) if t == " " => {
                    st.sender.emit_with("space", format!("{}", st.selected));
                    true
                }
                Key::Text(t) => {
                    st.query.push_str(t);
                    true
                }
                _ => false,
            })
            .child(col().child(text(s.query.as_str())))
    }

    let events = Rc::new(RefCell::new(VecDeque::new()));
    let mut host = PopupHost::with_mock_backend(Box::new(SimpleMock {
        events: Rc::clone(&events),
    }));
    let serial = host.record_input_serial(0, 1, PopupInputKind::Pointer);
    let placement =
        PopupPlacement::below(PopupAnchorRect::new(10.0, 10.0, 80.0, 24.0), (200.0, 120.0), 4.0);
    let spec = PopupSpec::new(placement)
        .grab(PopupGrabPolicy::RequireGrab)
        .trigger_serial(serial);
    let handle = host
        .open_stateful(
            &spec,
            |sender| FilterMenu {
                selected: 0,
                query: String::new(),
                sender,
            },
            view,
        )
        .into_handle()
        .expect("open mac popup");

    let mut focus = MacPopupKeyFocus::default();
    events.borrow_mut().push_back(BackendEvent::Configured {
        id: handle.id(),
        serial: 1,
        rect: PopupAnchorRect::new(10.0, 38.0, 200.0, 120.0),
    });
    for (id, focused) in focus.on_panel_shown(handle.id(), false, true, true) {
        events
            .borrow_mut()
            .push_back(BackendEvent::KeyboardFocus { id, focused });
    }
    drop(host.poll_events());
    assert!(host.owns_keyboard_focus());

    let send_key = |events: &Rc<RefCell<VecDeque<BackendEvent>>>,
                    focus: &MacPopupKeyFocus,
                    input: MacKeyInput<'_>,
                    seq: u32| {
        let routed = focus.route_key(input).expect("mac key routed");
        assert!(routed.consume_event);
        events
            .borrow_mut()
            .push_back(BackendEvent::KeyboardKey(Box::new(BackendKeyEvent {
                id: routed.target,
                seat: 0,
                serial: seq,
                physical: routed.translated.physical,
                logical: routed.translated.logical,
                text: routed.translated.text,
                consumed_mods: routed.translated.consumed_mods,
                logical_modifier: routed.translated.logical_modifier,
                mods: routed.translated.mods,
                modifier_state: routed.translated.modifier_state,
                pressed: input.pressed,
                repeat: input.repeat,
            })));
    };

    // ArrowDown x2 -> typeahead "hi" -> Enter -> Space -> Escape dismissal.
    send_key(&events, &focus, plain_input(0x7D, Some("\u{F701}")), 2);
    send_key(&events, &focus, plain_input(0x7D, Some("\u{F701}")), 3);
    send_key(&events, &focus, plain_input(0x04, Some("h")), 4);
    send_key(&events, &focus, plain_input(0x22, Some("i")), 5);
    send_key(&events, &focus, plain_input(0x24, Some("\r")), 6);
    send_key(&events, &focus, plain_input(0x31, Some(" ")), 7);
    drop(host.poll_events());

    assert_eq!(
        host.drain_actions(),
        vec![
            PopupAction::with_payload(handle.id(), "enter", "2:hi"),
            PopupAction::with_payload(handle.id(), "space", "2"),
        ]
    );

    send_key(
        &events,
        &focus,
        plain_input(MAC_KEYCODE_ESCAPE, Some("\u{001B}")),
        8,
    );
    let notes = host.poll_events();
    assert!(notes.contains(&PopupNotification::Dismissed {
        id: handle.id(),
        reason: PopupDismissReason::Escape,
    }));
    assert!(!host.has_live_popups());
    assert!(host.take_parent_focus_restore());
}