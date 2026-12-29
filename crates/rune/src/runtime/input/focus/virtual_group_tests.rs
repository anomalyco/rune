//! Headless `Runtime` tests for `focus_group` navigation (`Arrow`, `Home`, `End`,
//! `PageUp`/`PageDown`, and type-select via `El::virtual_row_labels`) across unmounted
//! `El::virtual_rows`.

use std::borrow::Cow;
use std::cell::Cell;

use crate::runtime::types::Node;
use crate::{
    Color, Cx, El, Env, GrowthSpec, Key, KeyEvent, Mods, Runtime, ScrollSpec, StateRef, col, el,
};

const COUNT: usize = 200;
const ROW_H: f32 = 24.0;
const VP_H: f32 = 120.0; // Exactly 5 rows visible per viewport page.

fn press<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(0.0);
}

fn scroll_offset<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    let id = rt
        .tree
        .iter_nodes()
        .find(|n| n.named(key))
        .unwrap_or_else(|| panic!("missing scroll viewport {key:?}"))
        .id;
    rt.scroll.scrolls[&id].offset
}

fn virtual_range<S: 'static>(rt: &Runtime<S>) -> std::ops::Range<usize> {
    rt.commit
        .virtuals
        .values()
        .next()
        .expect("expected one virtual list")
        .range
        .clone()
}

fn row_in_view<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    let e = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("expected mounted element keyed {key:?}"));
    e.rect[1] >= -0.5 && e.rect[1] + e.rect[3] <= VP_H + 0.5
}

struct ListApp {
    role: &'static str,
    labels: Vec<String>,
}

impl ListApp {
    fn new(role: &'static str) -> Self {
        let mut labels: Vec<String> = (0..COUNT).map(|i| format!("Item {i:03}")).collect();
        labels[0] = "Alpha 0".into();
        labels[150] = "Zephyr".into();
        labels[175] = "Zenith".into();
        Self { role, labels }
    }
}

fn list_view(s: &ListApp, _: &mut Cx<ListApp>) -> El {
    col().size(240.0, VP_H).child(
        col()
            .key("vp")
            .w_full()
            .h(VP_H)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("list")
                    .w_full()
                    .role(s.role)
                    .focus_group()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        s.labels.len(),
                        ROW_H,
                        |_: &ListApp, i| Cow::Owned(format!("row-{i}")),
                        |s: &ListApp, i| {
                            el()
                                .w_full()
                                .h(ROW_H)
                                .role("option")
                                .label(&s.labels[i])
                                .focusable(true)
                        },
                    )
                    .virtual_row_labels(|s: &ListApp, i| Cow::Borrowed(s.labels[i].as_str()))
                    .virtual_overscan(0.0, 0.0),
            ),
    )
}

#[test]
fn virtual_rows_200_home_end_page_arrow_and_type_select() {
    let mut rt = Runtime::new(
        ListApp::new("listbox"),
        list_view,
        (240.0, VP_H),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("row-0", true));
    rt.frame(0.0);
    assert_eq!(rt.presented_focus_key(), Some("row-0"));
    let init_range = virtual_range(&rt);
    assert!(!init_range.contains(&5), "initial window must stay virtualized: {init_range:?}");
    assert!(!init_range.contains(&199), "row 199 must start unmounted: {init_range:?}");

    // End jumps to and focuses row 199 without eagerly mounting all 200 rows.
    press(&mut rt, Key::End);
    assert_eq!(rt.presented_focus_key(), Some("row-199"));
    assert!(row_in_view(&rt, "row-199"), "row-199 must be scrolled into view");
    let end_range = virtual_range(&rt);
    assert!(end_range.contains(&199) && !end_range.contains(&0), "window moved to end: {end_range:?}");
    assert!(end_range.len() < 20, "End must not mount the whole list: {end_range:?}");

    // Home returns to and focuses row 0 at the top of the viewport.
    press(&mut rt, Key::Home);
    assert_eq!(rt.presented_focus_key(), Some("row-0"));
    assert!(row_in_view(&rt, "row-0"), "row-0 must be scrolled into view");
    assert!(scroll_offset(&rt, "vp") < 0.5, "Home must scroll back to top");
    assert!(!virtual_range(&rt).contains(&199));

    // PageDown / PageUp advance by viewport page across unmounted rows.
    for (key, want) in [
        (Key::PageDown, "row-4"),
        (Key::PageDown, "row-8"),
        (Key::PageDown, "row-12"),
        (Key::PageUp, "row-8"),
        (Key::PageUp, "row-4"),
        (Key::PageUp, "row-0"),
    ] {
        press(&mut rt, key.clone());
        assert_eq!(rt.presented_focus_key(), Some(want), "after {key:?}");
        assert!(row_in_view(&rt, want), "{want} must be scrolled into view after {key:?}");
    }

    // ArrowDown past the last mounted row scrolls, mounts, and focuses the next row (no early wrap).
    for want in ["row-1", "row-2", "row-3", "row-4"] {
        press(&mut rt, Key::Down);
        assert_eq!(rt.presented_focus_key(), Some(want));
    }
    assert!(!virtual_range(&rt).contains(&5), "row-5 must still be unmounted before crossing edge");
    press(&mut rt, Key::Down);
    assert_eq!(rt.presented_focus_key(), Some("row-5"));
    assert!(row_in_view(&rt, "row-5"), "row-5 must scroll into view on ArrowDown");
    press(&mut rt, Key::Down);
    assert_eq!(rt.presented_focus_key(), Some("row-6"));
    assert!(row_in_view(&rt, "row-6"));

    // ArrowUp above the first mounted row scrolls, mounts, and focuses the previous row.
    for want in ["row-5", "row-4", "row-3", "row-2"] {
        press(&mut rt, Key::Up);
        assert_eq!(rt.presented_focus_key(), Some(want));
    }
    assert!(!virtual_range(&rt).contains(&1), "row-1 must be unmounted before crossing top edge");
    press(&mut rt, Key::Up);
    assert_eq!(rt.presented_focus_key(), Some("row-1"));
    assert!(row_in_view(&rt, "row-1"), "row-1 must scroll into view on ArrowUp");
    press(&mut rt, Key::Up);
    assert_eq!(rt.presented_focus_key(), Some("row-0"));

    // Type-select jumps to and focuses an offscreen unmounted row, and cycles repeated letters.
    assert!(!virtual_range(&rt).contains(&150));
    press(&mut rt, Key::Text("z".into()));
    assert_eq!(rt.presented_focus_key(), Some("row-150"));
    assert!(row_in_view(&rt, "row-150"), "offscreen match row-150 must scroll into view");
    assert!(virtual_range(&rt).len() < 20, "type-select must not mount all rows");

    press(&mut rt, Key::Text("z".into()));
    assert_eq!(rt.presented_focus_key(), Some("row-175"));
    assert!(row_in_view(&rt, "row-175"), "repeated letter must cycle to next offscreen match");

    // After the type-select pause, a multi-character prefix matches across unmounted rows.
    rt.frame(1.5);
    press(&mut rt, Key::Home);
    assert_eq!(rt.presented_focus_key(), Some("row-0"));
    press(&mut rt, Key::Text("z".into()));
    assert_eq!(rt.presented_focus_key(), Some("row-150"));
    press(&mut rt, Key::Text("e".into()));
    assert_eq!(rt.presented_focus_key(), Some("row-150"));
    press(&mut rt, Key::Text("n".into()));
    assert_eq!(rt.presented_focus_key(), Some("row-175"));
    assert!(row_in_view(&rt, "row-175"));
}

#[test]
fn virtual_rows_wrapping_vs_clamped_roles_at_real_ends() {
    // Wrapping role (`listbox`): Up at row 0 wraps to real last row 199; Down at 199 wraps to 0.
    let mut wrap_rt = Runtime::new(
        ListApp::new("listbox"),
        list_view,
        (240.0, VP_H),
        Env::new(true, 1.0),
    );
    wrap_rt.frame(0.0);
    wrap_rt.update(|_, tx| tx.focus("row-0", true));
    wrap_rt.frame(0.0);
    press(&mut wrap_rt, Key::Up);
    assert_eq!(wrap_rt.presented_focus_key(), Some("row-199"));
    assert!(row_in_view(&wrap_rt, "row-199"));
    press(&mut wrap_rt, Key::Down);
    assert_eq!(wrap_rt.presented_focus_key(), Some("row-0"));
    assert!(row_in_view(&wrap_rt, "row-0"));

    // Clamped role (`list`): stops at real ends (0 and 199), but crosses the mounted window edge.
    let mut clamp_rt = Runtime::new(
        ListApp::new("list"),
        list_view,
        (240.0, VP_H),
        Env::new(true, 1.0),
    );
    clamp_rt.frame(0.0);
    clamp_rt.update(|_, tx| tx.focus("row-0", true));
    clamp_rt.frame(0.0);
    press(&mut clamp_rt, Key::Up);
    assert_eq!(clamp_rt.presented_focus_key(), Some("row-0"), "clamped list stops at real start");
    for _ in 0..5 {
        press(&mut clamp_rt, Key::Down);
    }
    assert_eq!(clamp_rt.presented_focus_key(), Some("row-5"), "clamped list still crosses mounted edge");
    press(&mut clamp_rt, Key::End);
    assert_eq!(clamp_rt.presented_focus_key(), Some("row-199"));
    press(&mut clamp_rt, Key::Down);
    assert_eq!(clamp_rt.presented_focus_key(), Some("row-199"), "clamped list stops at real end");
}

#[test]
fn virtual_rows_focus_follows_and_skips_non_focusable_headers() {
    struct HeaderApp {
        pressed: Vec<usize>,
    }

    fn is_header(i: usize) -> bool {
        matches!(i, 0 | 5 | 149 | 199)
    }

    fn label_of(i: usize) -> Cow<'static, str> {
        match i {
            149 => Cow::Borrowed("Z-Header"),
            151 => Cow::Borrowed("Zebra"),
            _ if is_header(i) => Cow::Borrowed(""),
            _ => Cow::Owned(format!("Entry {i}")),
        }
    }

    fn view(_: &HeaderApp, _: &mut Cx<HeaderApp>) -> El {
        col().size(240.0, VP_H).child(
            col()
                .key("vp")
                .w_full()
                .h(VP_H)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("list")
                        .w_full()
                        .role("listbox")
                        .focus_group()
                        .focus_follows()
                        .growth(GrowthSpec::default())
                        .virtual_rows(
                            COUNT,
                            ROW_H,
                            |_: &HeaderApp, i| Cow::Owned(format!("row-{i}")),
                            |_: &HeaderApp, i| {
                                if is_header(i) {
                                    el().w_full().h(ROW_H).role("heading")
                                } else {
                                    el()
                                        .w_full()
                                        .h(ROW_H)
                                        .role("option")
                                        .focusable(true)
                                        .on_press(move |s: &mut HeaderApp| s.pressed.push(i))
                                }
                            },
                        )
                        .virtual_row_labels(|_: &HeaderApp, i| label_of(i))
                        .virtual_overscan(0.0, 0.0),
                ),
        )
    }

    let mut rt = Runtime::new(
        HeaderApp { pressed: Vec::new() },
        view,
        (240.0, VP_H),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("row-1", true));
    rt.frame(0.0);
    assert_eq!(rt.presented_focus_key(), Some("row-1"));

    // End skips non-focusable header row 199, focuses row 198, and fires focus_follows on_press.
    press(&mut rt, Key::End);
    assert_eq!(rt.presented_focus_key(), Some("row-198"));
    assert_eq!(rt.state.pressed, [198]);

    // Home skips non-focusable header row 0, focuses row 1, and fires focus_follows on_press.
    press(&mut rt, Key::Home);
    assert_eq!(rt.presented_focus_key(), Some("row-1"));
    assert_eq!(rt.state.pressed, [198, 1]);

    // ArrowDown across mounted boundary skips non-focusable unmounted header row 5 to row 6.
    for _ in 0..3 {
        press(&mut rt, Key::Down);
    }
    assert_eq!(rt.presented_focus_key(), Some("row-4"));
    press(&mut rt, Key::Down);
    assert_eq!(rt.presented_focus_key(), Some("row-6"));
    assert_eq!(rt.state.pressed.last().copied(), Some(6));

    // Type-select skips unmounted non-focusable row 149 ("Z-Header") and lands on row 151 ("Zebra").
    press(&mut rt, Key::Text("z".into()));
    assert_eq!(rt.presented_focus_key(), Some("row-151"));
    assert_eq!(rt.state.pressed.last().copied(), Some(151));
    assert!(row_in_view(&rt, "row-151"));
}

#[test]
fn virtual_rows_ancestor_focus_group_container_focus_and_erased_labels() {
    struct ErasedApp {
        names: Vec<String>,
    }

    fn view(s: &ErasedApp, _: &mut Cx<ErasedApp>) -> El {
        col().size(240.0, VP_H).child(
            col()
                .key("group")
                .size(240.0, VP_H)
                .role("listbox")
                .focus_group()
                .focusable(true)
                .child(
                col()
                    .key("vp")
                    .w_full()
                    .h(VP_H)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key("rows")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                s.names.len(),
                                ROW_H,
                                |_: &ErasedApp, i| Cow::Owned(format!("row-{i}")),
                                |_: &ErasedApp, _| el().w_full().h(ROW_H).role("option").focusable(true),
                            )
                            .virtual_row_labels_erased(|st: StateRef<'_>, i| {
                                st.cast::<ErasedApp>()
                                    .and_then(|app| app.names.get(i))
                                    .map_or(Cow::Borrowed(""), |name| Cow::Borrowed(name.as_str()))
                            })
                            .virtual_overscan(0.0, 0.0),
                    ),
            ),
        )
    }

    let mut names: Vec<String> = (0..COUNT).map(|i| format!("Row {i:03}")).collect();
    names[120] = "Quartz".into();
    let mut rt = Runtime::new(ErasedApp { names }, view, (240.0, VP_H), Env::new(true, 1.0));
    rt.frame(0.0);

    // Container focus + End jumps straight to unmounted row 199.
    rt.update(|_, tx| tx.focus("group", true));
    rt.frame(0.0);
    assert_eq!(rt.presented_focus_key(), Some("group"));
    press(&mut rt, Key::End);
    assert_eq!(rt.presented_focus_key(), Some("row-199"));
    assert!(row_in_view(&rt, "row-199"));

    // Container focus + type-select via virtual_row_labels_erased jumps to unmounted row 120.
    rt.update(|_, tx| tx.focus("group", true));
    rt.frame(0.0);
    press(&mut rt, Key::Text("q".into()));
    assert_eq!(rt.presented_focus_key(), Some("row-120"));
    assert!(row_in_view(&rt, "row-120"));

    // Container focus + Home jumps back to unmounted row 0.
    rt.update(|_, tx| tx.focus("group", true));
    rt.frame(0.0);
    press(&mut rt, Key::Home);
    assert_eq!(rt.presented_focus_key(), Some("row-0"));
    assert!(row_in_view(&rt, "row-0"));
}

#[test]
fn virtual_rows_no_focus_follows_group_and_per_item() {
    struct FollowsApp {
        group_manual: bool,
        pressed: Vec<usize>,
    }

    fn view(s: &FollowsApp, _: &mut Cx<FollowsApp>) -> El {
        let mut list = col()
            .key("list")
            .w_full()
            .role(if s.group_manual { "tablist" } else { "listbox" })
            .focus_group();
        list = if s.group_manual {
            list.no_focus_follows()
        } else {
            list.focus_follows()
        };
        col().size(240.0, VP_H).child(
            col()
                .key("vp")
                .w_full()
                .h(VP_H)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    list.growth(GrowthSpec::default())
                        .virtual_rows(
                            COUNT,
                            ROW_H,
                            |_: &FollowsApp, i| Cow::Owned(format!("row-{i}")),
                            |s: &FollowsApp, i| {
                                let mut row = el()
                                    .w_full()
                                    .h(ROW_H)
                                    .role(if s.group_manual { "tab" } else { "option" })
                                    .focusable(true)
                                    .on_press(move |s: &mut FollowsApp| s.pressed.push(i));
                                if !s.group_manual && matches!(i, 1 | 199) {
                                    row = row.no_focus_follows();
                                }
                                row
                            },
                        )
                        .virtual_overscan(0.0, 0.0),
                ),
        )
    }

    // Group-level no_focus_follows() on a virtual tablist suppresses auto-press on both mounted
    // and unmounted tab rows.
    let mut manual_rt = Runtime::new(
        FollowsApp { group_manual: true, pressed: Vec::new() },
        view,
        (240.0, VP_H),
        Env::new(true, 1.0),
    );
    manual_rt.frame(0.0);
    manual_rt.update(|_, tx| tx.focus("row-0", true));
    manual_rt.frame(0.0);
    assert_eq!(manual_rt.presented_focus_key(), Some("row-0"));
    press(&mut manual_rt, Key::Down);
    assert_eq!(manual_rt.presented_focus_key(), Some("row-1"));
    press(&mut manual_rt, Key::End);
    assert_eq!(manual_rt.presented_focus_key(), Some("row-199"));
    assert!(manual_rt.state.pressed.is_empty(), "manual virtual tablist must not auto-press");

    // Per-item no_focus_follows() inside a focus_follows() virtual listbox skips auto-press on
    // opted-out mounted (row-1) and unmounted (row-199) rows while auto-pressing normal rows.
    let mut mixed_rt = Runtime::new(
        FollowsApp { group_manual: false, pressed: Vec::new() },
        view,
        (240.0, VP_H),
        Env::new(true, 1.0),
    );
    mixed_rt.frame(0.0);
    mixed_rt.update(|_, tx| tx.focus("row-0", true));
    mixed_rt.frame(0.0);
    assert_eq!(mixed_rt.presented_focus_key(), Some("row-0"));
    press(&mut mixed_rt, Key::Down);
    assert_eq!(mixed_rt.presented_focus_key(), Some("row-1"));
    assert!(mixed_rt.state.pressed.is_empty(), "opted-out mounted row must not auto-press");
    press(&mut mixed_rt, Key::Down);
    assert_eq!(mixed_rt.presented_focus_key(), Some("row-2"));
    assert_eq!(mixed_rt.state.pressed, [2]);
    press(&mut mixed_rt, Key::End);
    assert_eq!(mixed_rt.presented_focus_key(), Some("row-199"));
    assert_eq!(mixed_rt.state.pressed, [2], "opted-out unmounted row must not auto-press");
    press(&mut mixed_rt, Key::Up);
    assert_eq!(mixed_rt.presented_focus_key(), Some("row-198"));
    assert_eq!(mixed_rt.state.pressed, [2, 198]);
    press(&mut mixed_rt, Key::Home);
    assert_eq!(mixed_rt.presented_focus_key(), Some("row-0"));
    assert_eq!(mixed_rt.state.pressed, [2, 198, 0]);
}

#[test]
fn el_and_node_sizes_unchanged() {
    let (el_size, node_size) = (std::mem::size_of::<El>(), std::mem::size_of::<Node>());
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(el_size, 160, "El must remain 160 bytes");
        assert!(node_size <= 104, "Node must remain <= 104 bytes");
    }
    assert!(el_size <= 160 && node_size <= 104);
}

const PREFIX_COUNT: usize = 262_144;
const PREFIX_VP_H: f32 = 240.0; // 10 visible rows at ROW_H (24.0).
const PREFIX_DT: f64 = 1.0 / 120.0;

#[derive(Default)]
struct PrefixFollowsApp {
    keys_read: Cell<usize>,
    chosen: Option<usize>,
    calls: usize,
}

fn open_prefix_follows_list() -> Runtime<PrefixFollowsApp> {
    fn view(_: &PrefixFollowsApp, _: &mut Cx<PrefixFollowsApp>) -> El {
        col()
            .key("vp")
            .size(300.0, PREFIX_VP_H)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .role("listbox")
                    .focus_group()
                    .focus_follows()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        PREFIX_COUNT,
                        ROW_H,
                        |s: &PrefixFollowsApp, i| {
                            s.keys_read.set(s.keys_read.get() + 1);
                            Cow::Owned(format!("r{i}"))
                        },
                        |s: &PrefixFollowsApp, i| {
                            el().w_full()
                                .h(ROW_H)
                                .role("option")
                                .label(format!("Row {i}"))
                                .a11y_selected(s.chosen == Some(i))
                                .fill(if s.chosen == Some(i) { Color::BLACK } else { Color::WHITE })
                                .focusable(true)
                                .on_press(move |s: &mut PrefixFollowsApp| {
                                    s.calls += 1;
                                    s.chosen = Some(i);
                                })
                        },
                    )
                    .virtual_rows_version(0u64),
            )
    }

    let mut rt =
        Runtime::new(PrefixFollowsApp::default(), view, (300.0, PREFIX_VP_H), Env::new(true, 1.0));
    rt.set_system_reduced_motion(true);
    rt.set_system_caret_blink(None);
    let mut more = rt.frame(0.0);
    while more {
        more = rt.frame(PREFIX_DT);
    }
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    while rt.frame(PREFIX_DT) {}
    assert_eq!(rt.presented_focus_key(), Some("r0"));
    let rows = &rt.commit.virtuals["vp/rows"];
    assert!(rows.range.contains(&1) && rows.has_unhydrated_prefix());
    rt
}

#[test]
fn focus_follows_down_on_visible_and_past_overscan_keeps_prefix_bootstrap() {
    let mut rt = open_prefix_follows_list();
    rt.state.keys_read.set(0);

    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(PREFIX_DT);
    assert_eq!(rt.presented_focus_key(), Some("r1"));
    assert_eq!(rt.state.chosen, Some(1));
    assert_eq!(rt.state.calls, 1);
    assert_eq!(rt.state.keys_read.get(), 0, "visible neighbour must read zero keys");
    assert!(rt.commit.virtuals["vp/rows"].has_unhydrated_prefix());

    for i in 2..=22 {
        rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
        rt.frame(PREFIX_DT);
        assert_eq!(rt.state.chosen, Some(i));
    }
    let calls_before_enter = rt.state.calls;
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(PREFIX_DT);

    assert!(scroll_offset(&rt, "vp") > 0.0, "viewport must scroll past initial page");
    assert_eq!(rt.presented_focus_key(), Some("r22"));
    assert_eq!(rt.state.chosen, Some(22));
    assert_eq!(rt.state.calls, calls_before_enter + 1, "Enter must invoke on_press on r22");
    let rows = &rt.commit.virtuals["vp/rows"];
    assert!(rows.has_unhydrated_prefix(), "stepping past overscan must keep prefix bootstrap");
    assert!(rows.range.contains(&22), "r22 must be mounted, got {:?}", rows.range);
    assert!(
        rt.state.keys_read.get() < 64,
        "expected bounded incremental key reads, got {}",
        rt.state.keys_read.get(),
    );
}

#[test]
fn focus_follows_end_hydrates_once_without_rescanning() {
    let mut rt = open_prefix_follows_list();
    let initial_prefix = rt.commit.virtuals["vp/rows"].keys.len();
    assert!(initial_prefix < 64, "expected small initial prefix, got {initial_prefix}");
    rt.state.keys_read.set(0);

    rt.key(KeyEvent { key: Key::End, mods: Mods::default() });
    rt.frame(PREFIX_DT);

    assert_eq!(rt.presented_focus_key(), Some("r262143"));
    assert_eq!(rt.state.chosen, Some(PREFIX_COUNT - 1));
    assert_eq!(rt.state.calls, 1);
    let max = rt.scroll_max_f64("vp").expect("vp scroll max").1;
    assert!(max > 0.0);
    let off = scroll_offset(&rt, "vp");
    assert!((off - max).abs() < 1.0, "expected viewport at bottom ({max}), got {off}");
    let rows = &rt.commit.virtuals["vp/rows"];
    assert!(!rows.has_unhydrated_prefix(), "End must finish hydrating the prefix");
    assert_eq!(rows.keys.len(), PREFIX_COUNT);
    assert_eq!(
        rt.state.keys_read.get(),
        PREFIX_COUNT - initial_prefix,
        "End must hydrate remaining keys once without rescanning",
    );
}

#[test]
fn virtual_rows_focus_follows_end_and_home_with_overlapping_selected_row() {
    struct SelectApp {
        count: usize,
        selected: usize,
    }

    fn view(s: &SelectApp, _: &mut Cx<SelectApp>) -> El {
        let list = col()
            .key("list")
            .w_full()
            .role("list")
            .focus_group()
            .focus_follows()
            .growth(GrowthSpec::default())
            .virtual_rows(
                s.count,
                20.0,
                |_: &SelectApp, i| Cow::Owned(format!("item-{i}")),
                |s: &SelectApp, i| {
                    el().w_full()
                        .h(20.0)
                        .role("listitem")
                        .focusable(true)
                        .focus_selected(s.selected == i)
                        .on_press(move |s: &mut SelectApp| s.selected = i)
                },
            );
        col()
            .key("vp")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(list)
    }

    let mut saw_end_overlap = false;
    let mut saw_home_overlap = false;
    for count in 2..=40 {
        let mut rt = Runtime::new(
            SelectApp { count, selected: 0 },
            view,
            (200.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(1.0);
        rt.update(|_, tx| tx.focus("item-0", true));
        rt.frame(1.0);

        // Move to item-1, then jump to End while checking for an overlapping mounted window.
        rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
        rt.frame(1.0);
        let from_end = rt.state.selected;
        let last = count - 1;
        let last_was_unmounted = !virtual_range(&rt).contains(&last);
        rt.key(KeyEvent { key: Key::End, mods: Mods::default() });
        rt.frame(1.0);
        if last_was_unmounted && virtual_range(&rt).contains(&from_end) {
            saw_end_overlap = true;
        }
        let expected_last = format!("item-{last}");
        assert_eq!(rt.state.selected, last, "End must select last row for count={count}");
        assert_eq!(
            rt.presented_focus_key(),
            Some(expected_last.as_str()),
            "End must focus last row for count={count}",
        );

        // Symmetric check: step up one row, then jump to Home while the selected row may stay mounted.
        rt.key(KeyEvent { key: Key::Up, mods: Mods::default() });
        rt.frame(1.0);
        let from_home = rt.state.selected;
        let first_was_unmounted = !virtual_range(&rt).contains(&0);
        rt.key(KeyEvent { key: Key::Home, mods: Mods::default() });
        rt.frame(1.0);
        if first_was_unmounted && virtual_range(&rt).contains(&from_home) {
            saw_home_overlap = true;
        }
        assert_eq!(rt.state.selected, 0, "Home must select first row for count={count}");
        assert_eq!(
            rt.presented_focus_key(),
            Some("item-0"),
            "Home must focus first row for count={count}",
        );
    }
    assert!(saw_end_overlap, "expected at least one End jump with overlapping mounted window");
    assert!(saw_home_overlap, "expected at least one Home jump with overlapping mounted window");
}

#[test]
fn virtual_rows_focus_follows_arrow_and_variable_height_keep_selection_sync() {
    struct VarApp {
        selected: usize,
    }

    fn row_height(i: usize) -> f32 {
        if i % 2 == 0 { 28.0 } else { 20.0 }
    }

    fn view(_: &VarApp, _: &mut Cx<VarApp>) -> El {
        let list = col()
            .key("list")
            .w_full()
            .role("listbox")
            .focus_group()
            .focus_follows()
            .growth(GrowthSpec::default())
            .virtual_rows(
                24,
                20.0,
                |_: &VarApp, i| Cow::Owned(format!("v-{i}")),
                |s: &VarApp, i| {
                    el().w_full()
                        .h(row_height(i))
                        .role("option")
                        .focusable(true)
                        .focus_selected(s.selected == i)
                        .on_press(move |s: &mut VarApp| s.selected = i)
                },
            )
            .virtual_overscan(0.0, 0.0);
        col()
            .key("vp")
            .size(200.0, 120.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(list)
    }

    let mut rt = Runtime::new(VarApp { selected: 0 }, view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("v-0", true));
    rt.frame(0.0);

    // Step past the zero-overscan boundary so the target row is unmounted while the prior
    // selected row remains mounted.
    let mut crossed_unmounted = false;
    for expected in 1..=8 {
        let was_unmounted = !virtual_range(&rt).contains(&expected);
        press(&mut rt, Key::Down);
        if was_unmounted && virtual_range(&rt).contains(&(expected - 1)) {
            crossed_unmounted = true;
        }
        assert_eq!(rt.state.selected, expected);
        let key = format!("v-{expected}");
        assert_eq!(rt.presented_focus_key(), Some(key.as_str()));
    }
    assert!(crossed_unmounted, "expected ArrowDown to cross into an unmounted row");

    // Step back up across the top zero-overscan boundary as well.
    let mut crossed_up = false;
    for expected in (0..8).rev() {
        let was_unmounted = !virtual_range(&rt).contains(&expected);
        press(&mut rt, Key::Up);
        if was_unmounted && virtual_range(&rt).contains(&(expected + 1)) {
            crossed_up = true;
        }
        assert_eq!(rt.state.selected, expected);
        let key = format!("v-{expected}");
        assert_eq!(rt.presented_focus_key(), Some(key.as_str()));
    }
    assert!(crossed_up, "expected ArrowUp to cross into an unmounted row");

    // After navigation finishes, an app-driven selection change must still pull focus via
    // `sync_follows`.
    rt.update(|s, _| s.selected = 2);
    rt.frame(0.0);
    assert_eq!(rt.presented_focus_key(), Some("v-2"));
}

#[path = "virtual_focus_tests.rs"]
mod virtual_focus_tests;
