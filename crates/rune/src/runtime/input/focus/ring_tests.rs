//! The forced focus ring under `Cx::force_focus_rings`: which control owns it, how cheaply a
//! paint finds out, and what makes the cached owners stale.

use super::query::count_ring_scans;
use super::*;
use crate::{col, el, Color};

fn view(_: &(), cx: &mut Cx<()>) -> El {
    cx.force_focus_rings();
    col().key("root").size(200.0, 120.0)
        .child(el().key("plain").size(80.0, 28.0).focusable(true).role("button").fill(Color::WHITE))
        .child(col().key("wrapped").size(80.0, 28.0).focusable(true).role("button").fill(Color::WHITE)
            .child(el().key("part").size(20.0, 20.0).focus_ring(2.0, 0.0, Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 })))
}

#[test]
fn forced_rings_skip_a_control_whose_part_draws_its_own() {
    let mut rt = Runtime::new((), view, (200.0, 120.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let core = rt.core();
    let at = |key: &str| core.tree.nodes.iter().position(|n| n.key.as_deref() == Some(key)).expect(key);
    let plain = at("plain");
    let wrapped = at("wrapped");
    assert!(core.forced_default_ring(plain), "a plain control draws the default ring");
    assert!(!core.forced_default_ring(wrapped), "the part's own ring belongs to the control");
}

/// A window of 64 plain buttons, each drawing the forced default ring.
fn button_row() -> Runtime<()> {
    Runtime::new((), |_: &(), cx: &mut Cx<()>| {
        cx.force_focus_rings();
        col().key("root").size(400.0, 400.0).children((0..64).map(|i| {
            el().key(format!("b{i}")).size(40.0, 20.0).focusable(true).role("button").fill(Color::WHITE)
        }))
    }, (400.0, 400.0), Env::new(true, 2.0))
}

/// The tree indices of [`button_row`]'s buttons, in key order.
fn button_indices(core: &RuntimeCore) -> Vec<usize> {
    let mut at: Vec<(u32, usize)> = core.tree.nodes.iter().enumerate().filter_map(|(i, n)| {
        let k = n.key.as_deref()?.strip_prefix('b')?;
        Some((k.parse().ok()?, i))
    }).collect();
    at.sort();
    at.into_iter().map(|(_, i)| i).collect()
}

#[test]
fn forced_ring_owners_are_built_once_for_the_whole_paint() {
    let mut rt = button_row();
    rt.frame(0.0);
    let core = rt.core();
    let buttons = button_indices(core);
    assert_eq!(buttons.len(), 64);
    // A cold table: the paint before this may have filled it, and the count must be the build's.
    *core.commit.ring_owners.borrow_mut() = Default::default();
    let (rings, scans) = count_ring_scans(|| buttons.iter().filter(|&&i| core.forced_default_ring(i)).count());
    assert_eq!(rings, 64);
    assert!(scans <= 130, "the ring-owner table was rebuilt per control: {scans} node visits");
}

#[test]
fn a_paint_frame_keeps_the_ring_owner_table() {
    let mut rt = button_row();
    rt.frame(0.0);
    let buttons = button_indices(rt.core());
    let (core, _app) = rt.split_mut();
    assert!(core.forced_default_ring(buttons[0]), "a plain control draws the default ring");
    // `paint/build/finish.rs` bumps the build generation at the end of every painted frame while
    // the tree stays put. A 120 Hz scroll must not make the table be rebuilt.
    core.tree.build_gen = core.tree.build_gen.wrapping_add(1);
    let (rings, scans) = count_ring_scans(|| buttons.iter().filter(|&&i| core.forced_default_ring(i)).count());
    assert_eq!(rings, buttons.len());
    assert_eq!(scans, 0, "a paint frame rescanned the tree: {scans} node visits");
}

#[test]
fn pruning_exited_nodes_forgets_the_ring_owner_table() {
    let mut rt = button_row();
    rt.frame(0.0);
    let buttons = button_indices(rt.core());
    let (core, _app) = rt.split_mut();
    assert!(core.forced_default_ring(buttons[0]));
    // Pruning compacts `tree.nodes` and renumbers node indices between commits.
    core.prune_exited();
    let (rings, scans) = count_ring_scans(|| core.forced_default_ring(buttons[0]));
    assert!(rings, "the control still draws the default ring after pruning");
    assert!(scans > 0, "the ring owners kept indices from before the nodes were compacted");
}

#[test]
fn replacing_the_nodes_forgets_the_ring_owner_table() {
    let mut rt = button_row();
    rt.frame(0.0);
    let buttons = button_indices(rt.core());
    let (core, _app) = rt.split_mut();
    assert!(core.forced_default_ring(buttons[0]));
    // `prune_exited` (commit/prune.rs) and the mid-commit node swap both call this: node indices
    // may have shifted, so the table's indices are stale even though no commit happened.
    core.nodes_replaced();
    let (rings, scans) = count_ring_scans(|| core.forced_default_ring(buttons[0]));
    assert!(rings, "the control still draws the default ring after its node moved");
    assert!(scans > 0, "the ring owners kept indices from the nodes they were built for");
}
#[test]
fn nav_key_opening_popover_or_modal_enters_keyboard_modality_without_leaking() {
    #[derive(Default)]
    struct App { open_popover: bool, open_modal: bool, mode: u8 }
    fn view(s: &App, cx: &mut Cx<App>) -> El {
        cx.focus_into_popovers();
        let mut root = col().key("root").size(320.0, 240.0)
            .child(el().key("trig").size(80.0, 28.0).focusable(true).role("button").on_key(|s: &mut App, ev, tx| {
                if ev.key != Key::Down { return false; }
                match s.mode {
                    0 => tx.live_only(),
                    1 => s.open_popover = true,
                    _ => s.open_modal = true,
                }
                true
            }));
        if s.open_popover {
            root = root.child(col().key("pop").role("dialog").focus_return("trig")
                .absolute(0.0, 40.0).size(120.0, 40.0)
                .child(el().key("pop-btn").size(80.0, 28.0).focusable(true).role("button")));
        }
        if s.open_modal {
            root = root.child(col().key("modal").absolute(0.0, 90.0).size(120.0, 40.0)
                .focus_return("trig").modal(true, |s: &mut App| s.open_modal = false)
                .child(col().role("menu").focus_group()
                    .child(el().key("m0").size(80.0, 28.0).focusable(true).role("menuitem")
                        .focus_highlight(Color::WHITE))));
        }
        root
    }
    let click = |rt: &mut Runtime<App>, k: &str| {
        let (x, y) = rt.find(k).unwrap();
        rt.pointer_down(x, y); rt.pointer_up(x, y); rt.frame(0.0);
    };
    let focused = |rt: &Runtime<App>| {
        rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key).unwrap_or_default()
    };
    let ring = |rt: &Runtime<App>| rt.elements().iter().any(|e| e.focused && e.focus_visible);
    let down = |rt: &mut Runtime<App>| {
        rt.key(KeyEvent { key: Key::Down, mods: crate::Mods::default() }); rt.frame(0.0);
    };
    let mut rt = Runtime::new(App::default(), view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Consumed ArrowDown that does not open anything (live_only, no commit) stays in pointer mode
    // and must not leak pending_nav_key to a later timer/update-opened popover.
    click(&mut rt, "trig");
    down(&mut rt);
    assert_eq!((focused(&rt).as_str(), ring(&rt)), ("trig", false));
    rt.update(|s, _| s.open_popover = true);
    rt.frame(0.1);
    assert_eq!((focused(&rt).as_str(), ring(&rt)), ("trig", false));

    // Consumed ArrowDown that opens a non-modal popover enters it with keyboard modality.
    rt.update(|s, tx| { tx.instant(); s.open_popover = false; s.mode = 1; });
    rt.frame(0.0);
    for _ in 0..2 { rt.frame(1.0); }
    assert!(rt.find("pop").is_none());
    click(&mut rt, "trig");
    down(&mut rt);
    assert_eq!((focused(&rt).as_str(), ring(&rt)), ("pop-btn", true));

    // Consumed ArrowDown that opens a modal menu opens it as Opened::Dialog (not PointerMenu).
    rt.update(|s, tx| { tx.instant(); s.open_popover = false; s.mode = 2; });
    rt.frame(0.0);
    click(&mut rt, "trig");
    down(&mut rt);
    assert_eq!((focused(&rt).as_str(), ring(&rt)), ("m0", true));
    rt.key(KeyEvent { key: Key::Escape, mods: crate::Mods::default() });
    rt.frame(0.0);
    assert_eq!((rt.state.open_modal, focused(&rt).as_str(), ring(&rt)), (false, "trig", true));
}

#[test]
fn inert_combobox_arrow_down_keeps_focus_ring_hidden() {
    #[derive(Default)]
    struct App { presses: usize }
    fn view(_: &App, _: &mut Cx<App>) -> El {
        col().key("root").size(200.0, 120.0)
            .child(el().key("no-press").size(80.0, 28.0).focusable(true).role("combobox"))
            .child(el().key("aria-dis").size(80.0, 28.0).focusable(true).role("combobox")
                .disabled(true).on_press(|s: &mut App| s.presses += 1))
            .child(el().key("aria-only").size(80.0, 28.0).focusable(true).role("combobox")
                .aria_disabled(true).on_press(|s: &mut App| s.presses += 1))
    }
    let click = |rt: &mut Runtime<App>, k: &str| {
        let (x, y) = rt.find(k).unwrap();
        rt.pointer_down(x, y); rt.pointer_up(x, y); rt.frame(0.0);
    };
    let ring = |rt: &Runtime<App>| rt.elements().iter().any(|e| e.focused && e.focus_visible);
    let mut rt = Runtime::new(App::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for mods in [crate::Mods::default(), crate::Mods { alt: true, ..Default::default() }] {
        for k in ["no-press", "aria-only"] {
            click(&mut rt, k);
            rt.key(KeyEvent { key: Key::Down, mods }); rt.frame(0.0);
            assert!(!ring(&rt), "inert combobox {k} must not show focus ring");
        }
    }
    assert_eq!(rt.state.presses, 0);
}

#[test]
fn queued_secondary_press_after_arrow_down_opens_menu_in_pointer_mode() {
    #[derive(Default)]
    struct App { open: bool }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut root = col().key("root").size(240.0, 200.0)
            .child(el().key("trig").size(80.0, 28.0).focusable(true).role("button")
                .on_key(|_: &mut App, ev, tx| { if ev.key == Key::Down { tx.live_only(); true } else { false } })
                .on_secondary_press(|s: &mut App, _, _| s.open = true));
        if s.open {
            root = root.child(col().key("ctx").absolute(0.0, 40.0).size(100.0, 40.0)
                .focus_return("trig").modal(true, |s: &mut App| s.open = false)
                .child(col().role("menu").focus_group()
                    .child(el().key("c0").size(80.0, 28.0).focusable(true).role("menuitem")
                        .focus_highlight(Color::WHITE))));
        }
        root
    }
    let focused = |rt: &Runtime<App>| {
        rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key).unwrap_or_default()
    };
    let ring = |rt: &Runtime<App>| rt.elements().iter().any(|e| e.focused && e.focus_visible);
    let mut rt = Runtime::new(App::default(), view, (240.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (x, y) = rt.find("trig").unwrap();
    rt.pointer_down(x, y); rt.pointer_up(x, y); rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Down, mods: crate::Mods::default() });
    rt.secondary_down(x, y); rt.secondary_up(x, y);
    rt.frame(0.0);
    assert_eq!((rt.state.open, focused(&rt).as_str(), ring(&rt)), (true, "c0", false));
    rt.key(KeyEvent { key: Key::Escape, mods: crate::Mods::default() }); rt.frame(0.0);
    assert_eq!((rt.state.open, focused(&rt).as_str(), ring(&rt)), (false, "trig", false));
}
