//! Deterministic headless runtime tests for issue #4294:
//! - `SortableItem::on_press` / `on_press_tx` activates on `Enter` (via `.press_on_return()`) and
//!   `Space` whenever keyboard lift does not claim those keys (`AltArrowsOnly`, `Disabled`,
//!   non-draggable items under `Standard`, and read-only lists without `.state(...)`), while
//!   preserving `Space`/`Enter` keyboard lift-move-drop in `Standard` mode and `Alt+Arrow` direct
//!   moves in `AltArrowsOnly` mode.
//! - Pressable slots are focusable even under `SortableKeyboardMode::Disabled` and in read-only
//!   lists without `.state(...)`; non-pressable slots (including pointer-only `on_double_press`)
//!   do not become focusable in those modes.
//! - Focusable `SortableList` slots (eager flat, eager grouped, and virtual) and the lifted
//!   virtual list container apply the kit's inset `focus_ring` (`width = 2.0, offset = -2.0`)
//!   using `k.c.border_focus` instead of falling back to Rune's outward `default_focus_ring`.

use std::borrow::Cow;

use rune::{Color, Cx, El, Env, Key, KeyEvent, Mods, Runtime, SystemAccent, Tx, col, el, text};

use super::*;
use crate::Kit;

fn step_frames<S: 'static>(rt: &mut Runtime<S>, count: usize) {
    for _ in 0..count {
        rt.frame(1.0 / 60.0);
    }
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .map(|e| e.rect)
        .unwrap_or_else(|| panic!("element {key:?} should exist"))
}

fn premul_for_runtime(srgb: bool, c: Color) -> [f32; 4] {
    if srgb { c.premul_srgb(1.0) } else { c.premul(1.0) }
}

fn rgba_close(a: [f32; 4], b: [f32; 4]) -> bool {
    a.iter().zip(b.iter()).all(|(x, y)| (x - y).abs() < 0.02)
}

fn rect_close(a: [f32; 4], b: [f32; 4]) -> bool {
    a.iter().zip(b.iter()).all(|(x, y)| (x - y).abs() < 0.5)
}

#[derive(Clone)]
struct RowSpec {
    id: String,
    pressable: bool,
    use_tx: bool,
    double_press_only: bool,
    draggable: bool,
}

impl RowSpec {
    fn press(id: &str) -> Self {
        Self {
            id: id.into(),
            pressable: true,
            use_tx: false,
            double_press_only: false,
            draggable: true,
        }
    }

    fn press_tx(id: &str) -> Self {
        Self { use_tx: true, ..Self::press(id) }
    }

    fn plain(id: &str) -> Self {
        Self {
            id: id.into(),
            pressable: false,
            use_tx: false,
            double_press_only: false,
            draggable: true,
        }
    }
}

struct KbdPressApp {
    rows: Vec<RowSpec>,
    version: u64,
    sortable: SortableState,
    keyboard_mode: SortableKeyboardMode,
    bind_state: bool,
    use_virtual: bool,
    grouped: bool,
    scrollable: bool,
    show_default_button: bool,
    presses: Vec<String>,
    double_presses: Vec<String>,
    default_presses: usize,
    moves: Vec<SortableMove>,
}

impl KbdPressApp {
    fn new(
        rows: Vec<RowSpec>,
        keyboard_mode: SortableKeyboardMode,
        use_virtual: bool,
        bind_state: bool,
    ) -> Self {
        Self {
            rows,
            version: 0,
            sortable: SortableState::new(),
            keyboard_mode,
            bind_state,
            use_virtual,
            grouped: false,
            scrollable: false,
            show_default_button: false,
            presses: Vec::new(),
            double_presses: Vec::new(),
            default_presses: 0,
            moves: Vec::new(),
        }
    }

    fn ids(&self) -> Vec<&str> {
        self.rows.iter().map(|r| r.id.as_str()).collect()
    }

    fn build_item(row: &RowSpec) -> SortableItem {
        let mut item = SortableItem::new(
            &row.id,
            &row.id,
            el().w_full().h(32.0).child(text(&row.id)),
        )
        .draggable(row.draggable);
        if row.pressable {
            let id = row.id.clone();
            if row.use_tx {
                item = item.on_press(move |s: &mut KbdPressApp, _: &mut Tx| s.presses.push(id.clone()));
            } else {
                item = item.on_press(move |s: &mut KbdPressApp| s.presses.push(id.clone()));
            }
        }
        if row.double_press_only {
            let id = row.id.clone();
            item = item.on_double_press(move |s: &mut KbdPressApp| s.double_presses.push(id.clone()));
        }
        item
    }
}

fn kbd_press_view(s: &KbdPressApp, _: &mut Cx<KbdPressApp>) -> El {
    let k = Kit::neutral(true);
    let mut list = SortableList::new("slist")
        .gap(4.0)
        .keyboard_mode(s.keyboard_mode)
        .scrollable(s.scrollable);

    if s.use_virtual {
        list = list
            .virtual_rows(
                s.rows.len(),
                32.0,
                |s: &KbdPressApp, i| Cow::Borrowed(s.rows[i].id.as_str()),
                |s: &KbdPressApp, i| KbdPressApp::build_item(&s.rows[i]),
            )
            .virtual_rows_version(s.version);
    } else if s.grouped {
        let mut group = SortableGroup::new("g1", "Group 1");
        for row in &s.rows {
            group = group.item(KbdPressApp::build_item(row));
        }
        list = list.group(group);
    } else {
        list = list.items(s.rows.iter().map(KbdPressApp::build_item));
    }

    if s.bind_state {
        list = list
            .state(&s.sortable, |s: &mut KbdPressApp| &mut s.sortable)
            .on_move_tx(|s: &mut KbdPressApp, mv, tx| {
                let row = s.rows.remove(mv.from_index);
                s.rows.insert(mv.to_index, row);
                s.moves.push(mv);
                s.version += 1;
                tx.instant();
            });
    }

    let list_el = if s.scrollable { list.build(&k).w_full().h(120.0) } else { list.build(&k) };
    let mut root = col().w_full().h_full().child(list_el);
    if s.show_default_button {
        root = root.child(
            el().key("default-btn")
                .size(80.0, 24.0)
                .default_button()
                .on_press(|s: &mut KbdPressApp| s.default_presses += 1),
        );
    }
    root
}

#[test]
fn alt_arrows_only_enter_and_space_activate_on_press_and_preserve_alt_arrow_reorder() {
    for use_virtual in [false, true] {
        let mut app = KbdPressApp::new(
            vec![RowSpec::press("a"), RowSpec::plain("b"), RowSpec::press_tx("c")],
            SortableKeyboardMode::AltArrowsOnly,
            use_virtual,
            true,
        );
        app.show_default_button = true;

        let mut rt = Runtime::new(app, kbd_press_view, (240.0, 220.0), Env::new(true, 1.0));
        rt.set_tab_visits_controls(true);
        step_frames(&mut rt, 2);

        // Tab focuses pressable row "a".
        rt.key(KeyEvent::from(Key::Tab));
        step_frames(&mut rt, 1);
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some(item_key("slist", "a").as_str()),
            "virtual={use_virtual}"
        );

        // Role stays listitem.
        let tree = rt.accessibility_tree();
        assert!(
            tree.nodes.iter().any(|(_, n)| {
                n.role() == rune::a11y::Role::ListItem && n.label() == Some("a")
            }),
            "slot must retain ListItem role (virtual={use_virtual})"
        );

        // Bare Enter activates on_press and preempts default_button without lifting.
        rt.key(KeyEvent::from(Key::Enter));
        step_frames(&mut rt, 1);
        assert_eq!(rt.state.presses, vec!["a"], "Enter must fire on_press (virtual={use_virtual})");
        assert_eq!(rt.state.default_presses, 0, "Enter must preempt default button (virtual={use_virtual})");
        assert_eq!(rt.state.sortable.phase(), &SortablePhase::Idle);

        // Modified Enter must not activate on_press.
        rt.key(KeyEvent { key: Key::Enter, mods: Mods { shift: true, ..Mods::default() } });
        step_frames(&mut rt, 1);
        assert_eq!(rt.state.presses, vec!["a"], "Shift+Enter must not fire on_press (virtual={use_virtual})");

        // Bare Space also activates on_press without lifting.
        rt.key(KeyEvent::from(Key::Text(" ".into())));
        step_frames(&mut rt, 1);
        assert_eq!(rt.state.presses, vec!["a", "a"], "Space must fire on_press (virtual={use_virtual})");
        assert_eq!(rt.state.sortable.phase(), &SortablePhase::Idle);

        // Alt+ArrowDown still reorders immediately without triggering on_press.
        rt.key(KeyEvent { key: Key::Down, mods: Mods { alt: true, ..Mods::default() } });
        step_frames(&mut rt, 2);
        assert_eq!(rt.state.ids(), ["b", "a", "c"], "Alt+Down must reorder (virtual={use_virtual})");
        assert_eq!(rt.state.presses, vec!["a", "a"], "Alt+Down must not fire on_press (virtual={use_virtual})");
        assert_eq!(focused_key(&rt).as_deref(), Some(item_key("slist", "a").as_str()));

        // Non-pressable row "b" does not set press_on_return, so Enter still routes to default_button.
        rt.update(|_, tx| tx.focus(item_key("slist", "b"), true));
        step_frames(&mut rt, 1);
        rt.key(KeyEvent::from(Key::Enter));
        step_frames(&mut rt, 1);
        assert_eq!(
            rt.state.default_presses, 1,
            "non-pressable slot must not swallow Enter from default button (virtual={use_virtual})"
        );
        assert_eq!(rt.state.presses, vec!["a", "a"]);
    }
}

#[test]
fn disabled_and_read_only_pressable_slots_are_focusable_and_activate_on_enter_and_space() {
    for (use_virtual, bind_state) in [(false, true), (true, true), (false, false), (true, false)] {
        let mut b_dbl = RowSpec::plain("b");
        b_dbl.double_press_only = true;
        let mut app = KbdPressApp::new(
            vec![RowSpec::press("a"), b_dbl, RowSpec::press_tx("c")],
            SortableKeyboardMode::Disabled,
            use_virtual,
            bind_state,
        );
        app.show_default_button = true;

        let mut rt = Runtime::new(app, kbd_press_view, (240.0, 220.0), Env::new(true, 1.0));
        rt.set_tab_visits_controls(true);
        step_frames(&mut rt, 2);

        // Tab visits "a", skips pointer-only double-press "b", and lands on "c".
        rt.key(KeyEvent::from(Key::Tab));
        step_frames(&mut rt, 1);
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some(item_key("slist", "a").as_str()),
            "virtual={use_virtual} bind_state={bind_state}"
        );
        rt.key(KeyEvent::from(Key::Enter));
        step_frames(&mut rt, 1);
        assert_eq!(rt.state.presses, vec!["a"]);
        assert_eq!(rt.state.default_presses, 0);

        rt.key(KeyEvent::from(Key::Tab));
        step_frames(&mut rt, 1);
        assert_eq!(
            focused_key(&rt).as_deref(),
            Some(item_key("slist", "c").as_str()),
            "non-pressable row b must remain unfocusable (virtual={use_virtual} bind_state={bind_state})"
        );
        rt.key(KeyEvent::from(Key::Enter));
        rt.key(KeyEvent::from(Key::Text(" ".into())));
        step_frames(&mut rt, 1);
        assert_eq!(rt.state.presses, vec!["a", "c", "c"]);
        assert_eq!(rt.state.default_presses, 0);

        // Keyboard reordering stays disabled on Alt+Arrow.
        rt.key(KeyEvent { key: Key::Up, mods: Mods { alt: true, ..Mods::default() } });
        step_frames(&mut rt, 1);
        assert_eq!(rt.state.ids(), ["a", "b", "c"]);

        // Pointer drag still reorders when state is bound and suppresses on_press.
        if bind_state {
            let ra = rect_of(&rt, &item_key("slist", "a"));
            let rc = rect_of(&rt, &item_key("slist", "c"));
            let x = ra[0] + 24.0;
            let ya = ra[1] + ra[3] * 0.5;
            let drop_y = rc[1] + rc[3] * 0.8;
            rt.pointer_move(x, ya);
            rt.pointer_down(x, ya);
            rt.pointer_move(x, drop_y);
            step_frames(&mut rt, 1);
            rt.pointer_up(x, drop_y);
            step_frames(&mut rt, 2);
            assert_eq!(rt.state.ids(), ["b", "c", "a"], "virtual={use_virtual}");
            assert_eq!(rt.state.presses, vec!["a", "c", "c"], "drag must suppress on_press");
        }
    }
}

#[test]
fn standard_mode_keeps_space_enter_lift_on_draggable_and_activates_locked_on_enter() {
    for use_virtual in [false, true] {
        let mut locked = RowSpec::press("locked");
        locked.draggable = false;
        let app = KbdPressApp::new(
            vec![RowSpec::press("a"), RowSpec::press("b"), locked],
            SortableKeyboardMode::Standard,
            use_virtual,
            true,
        );

        let mut rt = Runtime::new(app, kbd_press_view, (240.0, 220.0), Env::new(true, 1.0));
        rt.set_tab_visits_controls(true);
        step_frames(&mut rt, 2);

        // Space lifts draggable row "a" without firing on_press; ArrowDown + Enter commits reorder.
        rt.key(KeyEvent::from(Key::Tab));
        step_frames(&mut rt, 1);
        assert_eq!(focused_key(&rt).as_deref(), Some(item_key("slist", "a").as_str()));

        rt.key(KeyEvent::from(Key::Text(" ".into())));
        step_frames(&mut rt, 2);
        assert_eq!(rt.state.sortable.keyboard_lifted_id(), Some("a"), "virtual={use_virtual}");
        assert!(rt.state.presses.is_empty(), "Space lift must not fire on_press (virtual={use_virtual})");

        rt.key(KeyEvent::from(Key::Down));
        step_frames(&mut rt, 1);
        rt.key(KeyEvent::from(Key::Enter));
        step_frames(&mut rt, 2);
        assert_eq!(rt.state.sortable.phase(), &SortablePhase::Idle);
        assert_eq!(rt.state.ids(), ["b", "a", "locked"], "virtual={use_virtual}");
        assert!(rt.state.presses.is_empty(), "Enter commit must not fire on_press (virtual={use_virtual})");

        // Bare Enter on draggable row "a" still lifts in Standard mode without firing on_press.
        rt.key(KeyEvent::from(Key::Enter));
        step_frames(&mut rt, 2);
        assert_eq!(rt.state.sortable.keyboard_lifted_id(), Some("a"), "virtual={use_virtual}");
        assert!(rt.state.presses.is_empty(), "Enter lift must not fire on_press (virtual={use_virtual})");
        rt.key(KeyEvent::from(Key::Escape));
        step_frames(&mut rt, 2);
        assert_eq!(rt.state.sortable.phase(), &SortablePhase::Idle);

        // Non-draggable pressable row "locked" has no keyboard lift, so Enter and Space fire on_press.
        rt.update(|_, tx| tx.focus(item_key("slist", "locked"), true));
        step_frames(&mut rt, 1);
        rt.key(KeyEvent::from(Key::Enter));
        step_frames(&mut rt, 1);
        assert_eq!(rt.state.sortable.keyboard_lifted_id(), None);
        assert_eq!(rt.state.presses, vec!["locked"], "Enter activates locked row (virtual={use_virtual})");
        rt.key(KeyEvent::from(Key::Text(" ".into())));
        step_frames(&mut rt, 1);
        assert_eq!(
            rt.state.presses,
            vec!["locked", "locked"],
            "Space activates locked row (virtual={use_virtual})"
        );
    }
}

fn assert_inset_kit_focus_ring<S: 'static>(
    rt: &Runtime<S>,
    target_key: &str,
    default_accent: Color,
    kit_color: Color,
    label: &str,
) {
    let default_ring = premul_for_runtime(rt.srgb_blend(), default_accent.alpha(0.5));
    let kit_ring = premul_for_runtime(rt.srgb_blend(), kit_color);
    assert!(
        !rt.instances.iter().any(|i| rgba_close(i.border, default_ring)),
        "{label}: drew Rune's outward default focus ring instead of Kit::focus_ring"
    );
    let slot_rect = rect_of(rt, target_key);
    let nodes = rt.spatial_nodes();
    let resolve = |i: &rune::render::Instance| {
        let Some(n) = (i.spatial_id() != 0).then(|| nodes.get(usize::from(i.spatial_id()))).flatten() else {
            return (i.rect, i.clip);
        };
        let [dx, dy] = n.offset;
        let rect = [i.rect[0] + dx, i.rect[1] + dy, i.rect[2], i.rect[3]];
        let clip = [
            (i.clip[0] + dx).max(n.clip[0]),
            (i.clip[1] + dy).max(n.clip[1]),
            (i.clip[2] + dx).min(n.clip[2]),
            (i.clip[3] + dy).min(n.clip[3]),
        ];
        (rect, clip)
    };
    let ring = rt.instances.iter().find_map(|i| {
        let (rect, clip) = resolve(i);
        (rgba_close(i.border, kit_ring)
            && (i.params[0] - 2.0).abs() < 0.1
            && rect_close(rect, slot_rect))
            .then_some((rect, clip))
    });
    let Some((ring_rect, ring_clip)) = ring else {
        let matching_borders: Vec<_> = rt
            .instances
            .iter()
            .filter(|i| rgba_close(i.border, kit_ring))
            .map(|i| {
                let (rect, clip) = resolve(i);
                (rect, i.params[0], clip)
            })
            .collect();
        panic!(
            "{label}: expected inset Kit::focus_ring (width=2, offset=-2) matching slot rect {slot_rect:?}; found {matching_borders:?}"
        );
    };
    assert!(
        ring_rect[0] >= ring_clip[0] - 0.5
            && ring_rect[0] + ring_rect[2] <= ring_clip[2] + 0.5,
        "{label}: inset focus ring {ring_rect:?} must stay inside clip {ring_clip:?} horizontally",
    );
}

#[test]
fn focusable_sortable_slots_and_lifted_virtual_container_draw_inset_kit_focus_ring() {
    let pink = Color { r: 1.0, g: 0.0, b: 0.5, a: 1.0 };
    let kit_color = Kit::neutral(true).c.border_focus;

    let cases = [
        ("eager-flat-standard-plain", SortableKeyboardMode::Standard, false, false, true, false),
        ("eager-flat-alt-press", SortableKeyboardMode::AltArrowsOnly, false, false, true, true),
        ("eager-flat-disabled-press", SortableKeyboardMode::Disabled, false, false, true, true),
        ("eager-flat-readonly-press", SortableKeyboardMode::Disabled, false, false, false, true),
        ("eager-grouped-alt-press", SortableKeyboardMode::AltArrowsOnly, false, true, true, true),
        ("virtual-standard-plain", SortableKeyboardMode::Standard, true, false, true, false),
        ("virtual-alt-press", SortableKeyboardMode::AltArrowsOnly, true, false, true, true),
        ("virtual-disabled-press", SortableKeyboardMode::Disabled, true, false, true, true),
        ("virtual-readonly-press", SortableKeyboardMode::Disabled, true, false, false, true),
    ];

    for (label, mode, use_virtual, grouped, bind_state, pressable) in cases {
        let rows = if pressable {
            vec![RowSpec::press("a"), RowSpec::press("b"), RowSpec::press("c")]
        } else {
            vec![RowSpec::plain("a"), RowSpec::plain("b"), RowSpec::plain("c")]
        };
        let mut app = KbdPressApp::new(rows, mode, use_virtual, bind_state);
        app.grouped = grouped;
        app.scrollable = true;

        let mut rt = Runtime::new(app, kbd_press_view, (240.0, 120.0), Env::new(true, 1.0));
        rt.set_tab_visits_controls(true);
        rt.set_system_accent(SystemAccent::new(pink, pink));
        step_frames(&mut rt, 2);

        rt.key(KeyEvent::from(Key::Tab));
        rt.frame(0.0);
        let a_key = item_key("slist", "a");
        assert_eq!(focused_key(&rt).as_deref(), Some(a_key.as_str()), "{label}");
        assert_inset_kit_focus_ring(&rt, &a_key, pink, kit_color, label);
    }

    // Virtual container itself uses Kit::focus_ring (not outward default ring) while keyboard-lifted.
    let mut app = KbdPressApp::new(
        vec![RowSpec::plain("a"), RowSpec::plain("b"), RowSpec::plain("c")],
        SortableKeyboardMode::Standard,
        true,
        true,
    );
    app.scrollable = true;
    let mut rt = Runtime::new(app, kbd_press_view, (240.0, 120.0), Env::new(true, 1.0));
    rt.set_tab_visits_controls(true);
    rt.set_system_accent(SystemAccent::new(pink, pink));
    step_frames(&mut rt, 2);

    rt.key(KeyEvent::from(Key::Tab));
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::Text(" ".into())));
    step_frames(&mut rt, 2);
    assert_eq!(focused_key(&rt).as_deref(), Some("slist"));
    assert_inset_kit_focus_ring(&rt, "slist", pink, kit_color, "virtual-lifted-container");
}