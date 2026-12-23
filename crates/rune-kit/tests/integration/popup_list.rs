use rune::{Align, Cx, El, Env, Key, KeyEvent, Mods, Runtime, Side, TextEdit, col, icon, text};
use rune_kit::{Kit, PopupItem, PopupList, TextInput, root};

use crate::support::settle;

#[derive(Default)]
struct State {
    composer: TextEdit,
    open: bool,
    count: usize,
    active: Option<usize>,
    hovered: Vec<usize>,
    chosen: Vec<String>,
    animate: bool,
}

fn item_for(k: &Kit, i: usize) -> PopupItem {
    PopupItem::new(format!("cmd-{i}"), format!("/command-{i:02}"))
        .description(format!("Action {i}"))
        .leading(icon(&rune_kit::glyphs::SPARKLE, 14.0).color(k.c.icon_muted))
        .trailing(text("⏎").font(k.ty.small_medium).color(k.c.text_faint))
        .disabled(i == 1)
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let field = TextInput::new(&s.composer)
        .placeholder("Type a command…")
        .animate_edit_layout()
        .on_edit(|s: &mut State| &mut s.composer)
        .on_key(|s: &mut State, ev, _| match ev.key {
            Key::Down => {
                if s.count > 0 {
                    s.active = Some((s.active.unwrap_or(0) + 1) % s.count);
                }
                true
            }
            Key::Up => {
                if s.count > 0 {
                    s.active = Some(s.active.unwrap_or(0).checked_sub(1).unwrap_or(s.count - 1));
                }
                true
            }
            _ => false,
        })
        .build(&k)
        .key("composer");
    let items: Vec<_> = (0..s.count).map(|i| item_for(&k, i)).collect();
    PopupList::new("commands", "composer")
        .anchored("composer", Side::Bottom, Align::Start, 4.0)
        .open(s.open)
        .animate_filtering(s.animate)
        .items(items)
        .active(s.active)
        .empty_message("No matching commands")
        .label("Commands")
        .on_active(|s: &mut State, i| {
            s.active = Some(i);
            s.hovered.push(i);
        })
        .on_choose(|s: &mut State, id, _| {
            s.chosen.push(id.into());
        })
        .build(&k, &mut layer);
    root(col().padding(16.0).child(field), layer)
}

fn runtime(count: usize) -> Runtime<State> {
    let mut composer = TextEdit::new("");
    composer.focused = true;
    let s = State {
        composer,
        open: true,
        count,
        active: Some(0),
        ..State::default()
    };
    let mut rt = Runtime::new(s, view, (480.0, 480.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

#[test]
fn option_changes_5_2_0_3_spring_height_fade_rows_and_toggle_empty_state() {
    let mut rt = runtime(5);
    rt.update(|s, _| s.animate = true);
    settle(&mut rt, 1.0 / 60.0, 60);
    let find = |rt: &Runtime<State>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key));
    let h5 = find(&rt, "commands-content").unwrap().rect[3];
    assert_eq!(find(&rt, "empty").unwrap().opacity, 0.0);
    assert_eq!(find(&rt, "empty").unwrap().rect[3], 0.0);

    // 5 -> 2 items: height springs down and removed rows fade out.
    rt.update(|s, _| s.count = 2);
    rt.frame(1.0 / 60.0);
    let fading = find(&rt, "commands-option-cmd-4").expect("removed row stays mounted while fading out");
    assert!(fading.opacity > 0.0 && fading.opacity < 1.0, "row opacity {}", fading.opacity);
    let mid_5_to_2 = find(&rt, "commands-content").unwrap().rect[3];
    assert!(mid_5_to_2 < h5 && mid_5_to_2 > 64.0, "height springs from {h5}, got {mid_5_to_2}");
    let mut last = mid_5_to_2;
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
        let h = find(&rt, "commands-content").unwrap().rect[3];
        assert!((h - last).abs() < 25.0, "popup height jumped {last} -> {h}");
        last = h;
    }
    let h2 = last;
    assert!((h2 - 64.0).abs() < 1.0, "settled 2-item height {h2}");
    assert_eq!(find(&rt, "empty").unwrap().opacity, 0.0);

    // 2 -> 0 items: height springs to empty state and empty message becomes visible.
    rt.update(|s, _| s.count = 0);
    rt.frame(1.0 / 60.0);
    assert!(find(&rt, "empty").unwrap().opacity > 0.0);
    let mid_2_to_0 = find(&rt, "commands-content").unwrap().rect[3];
    assert!(mid_2_to_0 < h2 && mid_2_to_0 > 36.0, "height springs from {h2} toward empty, got {mid_2_to_0}");
    settle(&mut rt, 1.0 / 60.0, 60);
    let h0 = find(&rt, "commands-content").unwrap().rect[3];
    assert!((h0 - 36.0).abs() < 1.0, "settled empty height {h0}");
    assert_eq!(find(&rt, "empty").unwrap().opacity, 1.0);
    assert!((find(&rt, "empty").unwrap().rect[3] - 28.0).abs() < 1.0);

    // 0 -> 3 items: height springs back up and empty state hides.
    rt.update(|s, _| {
        s.count = 3;
        s.active = Some(0);
    });
    rt.frame(1.0 / 60.0);
    assert!(find(&rt, "empty").unwrap().opacity < 1.0);
    let mid_0_to_3 = find(&rt, "commands-content").unwrap().rect[3];
    assert!(mid_0_to_3 > h0 && mid_0_to_3 < 92.0, "height springs from {h0} toward 3 items, got {mid_0_to_3}");
    settle(&mut rt, 1.0 / 60.0, 60);
    let h3 = find(&rt, "commands-content").unwrap().rect[3];
    assert!((h3 - 92.0).abs() < 1.0, "settled 3-item height {h3}");
    assert_eq!(find(&rt, "empty").unwrap().opacity, 0.0);
}

/// By default a change to the rows lands in its frame, though the composer's edits animate the
/// layout, while opening, closing and the hover highlight keep their motion.
#[test]
fn option_changes_land_at_once_by_default() {
    let find = |rt: &Runtime<State>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key));
    let mut rt = runtime(5);
    rt.update(|s, _| s.open = false);
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.open = true);
    rt.frame(1.0 / 60.0);
    let opening = find(&rt, "commands-content").unwrap();
    assert!(opening.opacity < 1.0 || opening.scale < 1.0, "the popover enters: {} at {}", opening.opacity, opening.scale);
    settle(&mut rt, 1.0 / 60.0, 60);

    for (count, height) in [(2, 64.0), (0, 36.0), (3, 92.0)] {
        // The composer's text changes too, in a commit that animates its layout.
        rt.key(KeyEvent { key: Key::Text("x".into()), mods: Mods::default() });
        rt.update(|s, _| {
            s.count = count;
            s.active = (count > 0).then_some(0);
        });
        rt.frame(1.0 / 60.0);
        let h = find(&rt, "commands-content").unwrap().rect[3];
        assert!((h - height).abs() < 0.05, "{count} rows: {h}");
        assert!(rt.elements().iter().all(|e| !e.exiting), "{count} rows: nothing is left fading out");
        for i in 0..count {
            assert_eq!(find(&rt, &format!("commands-option-cmd-{i}")).unwrap().opacity, 1.0, "row {i} is whole");
        }
        let empty = find(&rt, "empty").unwrap();
        assert_eq!(empty.opacity, if count == 0 { 1.0 } else { 0.0 });
    }

    let row = find(&rt, "commands-option-cmd-2").unwrap().rect;
    let fill = |rt: &Runtime<State>| find(rt, "commands-option-cmd-2").unwrap().fill.a;
    rt.pointer_move(row[0] + 10.0, row[1] + 10.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.active, Some(2));
    let hovered = fill(&rt);
    rt.frame(1.0 / 60.0);
    assert!(fill(&rt) > hovered, "the highlight still eases in: {hovered} → {}", fill(&rt));

    rt.update(|s, _| s.open = false);
    rt.frame(1.0 / 60.0);
    let closing = find(&rt, "commands-content").expect("the popover is still closing");
    assert!(closing.exiting && (closing.opacity < 1.0 || closing.scale < 1.0), "it leaves: {} at {}", closing.opacity, closing.scale);
}

#[test]
fn active_index_scrolls_into_view_and_updates_listbox_accessibility() {
    let mut rt = runtime(40);
    let find = |rt: &Runtime<State>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key));
    let listbox = find(&rt, "viewport").unwrap();
    assert_eq!(listbox.role, "listbox");
    assert_eq!(listbox.label.as_deref(), Some("Commands"));
    let first = find(&rt, "commands-option-cmd-0").unwrap();
    assert_eq!(first.role, "option");
    assert!(first.item_selected);

    // Moving active to the last item (via Up key in the outside field) reveals the offscreen row.
    rt.key(KeyEvent { key: Key::Up, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.active, Some(39));
    let last = find(&rt, "commands-option-cmd-39").expect("active virtual row is mounted and revealed");
    assert!(last.visible[3] > 0.0, "last row visible rect {:?}", last.visible);
    assert!(last.item_selected);
    let listbox = find(&rt, "viewport").unwrap();
    assert_eq!(listbox.label.as_deref(), Some("Commands"));
}

#[test]
fn hover_fires_on_active_click_fires_on_choose_and_outside_text_edit_keeps_focus() {
    let mut rt = runtime(5);
    settle(&mut rt, 1.0 / 60.0, 60);
    // Typing while open goes straight to the outside TextEdit without moving focus into the popup.
    rt.key(KeyEvent { key: Key::Text("/re".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.composer.text, "/re");
    assert!(rt.state.composer.focused);
    assert!(rt.elements().iter().filter(|e| e.role == "option").all(|e| !e.focusable && !e.focused));

    // Hovering option 2 fires on_active(s, 2).
    let (x2, y2) = rt.find("commands-option-cmd-2").unwrap();
    rt.pointer_move(x2, y2);
    rt.frame(0.0);
    assert_eq!(rt.state.hovered, [2]);
    assert_eq!(rt.state.active, Some(2));
    assert_eq!(
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some("viewport")).unwrap().label.as_deref(),
        Some("Commands")
    );

    // Clicking disabled option 1 neither chooses nor blurs the outside TextEdit.
    let (x1, y1) = rt.find("commands-option-cmd-1").unwrap();
    rt.pointer_down(x1, y1);
    rt.pointer_up(x1, y1);
    rt.frame(0.0);
    assert!(rt.state.chosen.is_empty());
    assert!(rt.state.composer.focused);

    // Clicking enabled option 2 fires on_choose and leaves focus in the outside TextEdit so typing continues.
    rt.pointer_down(x2, y2);
    rt.pointer_up(x2, y2);
    rt.frame(0.0);
    assert_eq!(rt.state.chosen, ["cmd-2"]);
    assert!(rt.state.composer.focused);
    rt.key(KeyEvent { key: Key::Text("view".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.composer.text, "/review");
}

#[test]
fn hover_changes_do_not_scroll_now_or_on_the_next_frame() {
    let mut rt = runtime(40);
    settle(&mut rt, 1.0 / 60.0, 60);
    let row = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("commands-option-cmd-8")).unwrap();
    let (x, y) = (row.visible[0] + 10.0, row.visible[1] + 2.0);
    let before = row.rect;
    rt.pointer_move(x, y);
    rt.frame(0.0);
    assert_eq!(rt.state.active, Some(8));
    for _ in 0..3 { rt.frame(1.0 / 60.0); }
    let after = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("commands-option-cmd-8")).unwrap().rect;
    assert_eq!(before, after, "hovering a partly clipped row must not reveal it");
    assert_eq!(rt.state.hovered, [8]);
}

#[test]
fn pressing_popup_padding_or_empty_state_keeps_the_composer_focused() {
    for count in [0, 3] {
        let mut rt = runtime(count);
        settle(&mut rt, 1.0 / 60.0, 60);
        let popup = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("commands-content")).unwrap().rect;
        let (x, y) = (popup[0] + 1.0, popup[1] + 1.0);
        rt.pointer_down(x, y); rt.pointer_up(x, y); rt.frame(0.0);
        assert!(rt.state.composer.focused, "padding, count {count}");
        if count == 0 {
            let (x, y) = rt.find("empty").unwrap();
            rt.pointer_down(x, y); rt.pointer_up(x, y); rt.frame(0.0);
            assert!(rt.state.composer.focused, "empty state");
        }
    }
}

#[test]
fn ordinary_listbox_selection_does_not_reveal_and_press_still_blurs() {
    fn ordinary(s: &State, _: &mut Cx<State>) -> El {
        let k = Kit::neutral(true);
        col().child(TextInput::new(&s.composer).on_edit(|s: &mut State| &mut s.composer).build(&k))
            .child(col().key("ordinary-list").role("listbox").h(100.0)
                .scroll(rune::ScrollSpec { stick_bottom: false })
                .child(col().growth(rune::GrowthSpec::default()).virtualize(28.0).children((0..40).map(|i| {
                    rune::el().key(format!("row-{i}")).role("option").h(28.0)
                        .focus_selected(s.active == Some(i)).on_press(|_: &mut State| {})
                }))))
    }
    let mut s = State::default();
    s.composer.focused = true;
    s.active = Some(39);
    let mut rt = Runtime::new(s, ordinary, (480.0, 480.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let first = |rt: &Runtime<State>| rt.elements().into_iter().find(|e| e.key.as_deref() == Some("row-0")).unwrap();
    assert!(first(&rt).visible[3] > 0.0, "restoring selection must not scroll");
    rt.update(|s, _| s.active = Some(38)); rt.frame(0.0);
    assert!(first(&rt).visible[3] > 0.0, "programmatic selection must not scroll");
    let (x, y) = rt.find("row-0").unwrap();
    rt.pointer_down(x, y); rt.pointer_up(x, y); rt.frame(0.0);
    assert!(!rt.state.composer.focused, "ordinary listbox presses still blur the field");
}

#[test]
fn popup_item_label_with_draws_custom_element_and_keeps_plain_a11y_label() {
    #[derive(Default)]
    struct RichState {
        composer: TextEdit,
        active: Option<usize>,
        chosen: Vec<String>,
    }

    fn rich_view(s: &RichState, _: &mut Cx<RichState>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let field = TextInput::new(&s.composer)
            .placeholder("Filter…")
            .on_edit(|s: &mut RichState| &mut s.composer)
            .build(&k)
            .key("composer");
        let match_row = |key: &'static str, head: &'static str, tail: &'static str| {
            rune::row()
                .key(key)
                .center_y()
                .child(text(head).font(k.ty.ui_medium).color(k.c.text_accent))
                .child(text(tail).font(k.ty.ui_compact).color(k.c.text_base))
        };
        let items = [
            PopupItem::new("review", "/review")
                .label_with(match_row("rich-review", "/rev", "iew"))
                .description("Review branch changes")
                .trailing(text("⏎").key("trail-review").font(k.ty.small_medium).color(k.c.text_faint)),
            PopupItem::new("compact", "/compact")
                .label_with(match_row("rich-compact", "/com", "pact"))
                .trailing(text("⌘K").key("trail-compact").font(k.ty.small_medium).color(k.c.text_faint)),
            PopupItem::new("locked", "/locked")
                .label_with(match_row("rich-locked", "/loc", "ked"))
                .disabled(true),
        ];
        PopupList::new("rich", "composer")
            .open(true)
            .width(300.0)
            .items(items)
            .active(s.active)
            .label("Rich commands")
            .on_active(|s: &mut RichState, i| s.active = Some(i))
            .on_choose(|s: &mut RichState, id, _| s.chosen.push(id.to_owned()))
            .build(&k, &mut layer);
        root(col().padding(16.0).child(field), layer)
    }

    let mut composer = TextEdit::new("");
    composer.focused = true;
    let mut rt = Runtime::new(
        RichState { composer, active: Some(0), chosen: Vec::new() },
        rich_view,
        (480.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    settle(&mut rt, 1.0 / 60.0, 30);

    let find = |rt: &Runtime<RichState>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key));
    let opt0 = find(&rt, "rich-option-review").expect("rich option with description");
    assert_eq!(opt0.label.as_deref(), Some("/review"), "plain label stays on ElementInfo::label");
    let custom0 = find(&rt, "rich-review").expect("custom label_with element mounts");
    assert!(custom0.target[2] > 0.0 && custom0.target[3] > 0.0);

    // Without description, label_with grows so trailing stays near the right edge.
    let opt1 = find(&rt, "rich-option-compact").expect("rich option without description");
    assert_eq!(opt1.label.as_deref(), Some("/compact"));
    let custom1 = find(&rt, "rich-compact").expect("custom label_with element mounts");
    let trail1 = find(&rt, "trail-compact").expect("trailing hint");
    assert!(
        custom1.target[0] + custom1.target[2] <= trail1.target[0] + 0.5,
        "rich label {:?} does not overlap trailing {:?}",
        custom1.target,
        trail1.target,
    );
    assert!(
        trail1.target[0] > opt1.target[0] + opt1.target[2] * 0.5,
        "trailing {:?} stays near right edge of {:?}",
        trail1.target,
        opt1.target,
    );

    // Clicking disabled rich item does nothing; clicking enabled rich item fires on_choose and keeps focus.
    let (dx, dy) = rt.find("rich-option-locked").unwrap();
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    rt.frame(0.0);
    assert!(rt.state.chosen.is_empty());
    assert!(rt.state.composer.focused);

    let (x, y) = rt.find("rich-option-compact").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert_eq!(rt.state.chosen, ["compact"]);
    assert!(rt.state.composer.focused);
}

#[test]
fn popup_list_build_list_mounts_standalone_listbox_with_handlers_and_empty_state() {
    #[derive(Default)]
    struct InlineState {
        composer: TextEdit,
        count: usize,
        active: Option<usize>,
        hovered: Vec<usize>,
        chosen: Vec<String>,
    }

    fn inline_view(s: &InlineState, _: &mut Cx<InlineState>) -> El {
        let k = Kit::neutral(true);
        let field = TextInput::new(&s.composer)
            .placeholder("Type…")
            .on_edit(|s: &mut InlineState| &mut s.composer)
            .build(&k)
            .key("composer");
        let items = (0..s.count).map(|i| {
            PopupItem::new(format!("id-{i}"), format!("Item {i}")).disabled(i == 1)
        });
        let list = PopupList::new("inline", "")
            // build_list does not gate on open(false); caller owns visibility.
            .open(false)
            .label("Inline completions")
            .max_height(140.0)
            .empty_message("Nothing matches")
            .items(items)
            .active(s.active)
            .on_active(|s: &mut InlineState, i| {
                s.active = Some(i);
                s.hovered.push(i);
            })
            .on_choose(|s: &mut InlineState, id, _| s.chosen.push(id.to_owned()))
            .build_list(&k);
        let panel = col().key("custom-panel").w(280.0).padding(4.0).child(list);
        col().padding(16.0).gap(8.0).child(field).child(panel)
    }

    let mut composer = TextEdit::new("");
    composer.focused = true;
    let mut rt = Runtime::new(
        InlineState { composer, count: 3, active: Some(0), hovered: Vec::new(), chosen: Vec::new() },
        inline_view,
        (480.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let find = |rt: &Runtime<InlineState>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key));
    let listbox = find(&rt, "viewport").expect("standalone listbox viewport");
    assert_eq!(listbox.role, "listbox");
    assert_eq!(listbox.label.as_deref(), Some("Inline completions"));
    assert!(find(&rt, "inline-content").is_none(), "build_list mounts no anchored popover wrapper");

    // Hover and click work on enabled items; disabled item is ignored; composer keeps focus.
    let (x2, y2) = rt.find("inline-option-id-2").unwrap();
    rt.pointer_move(x2, y2);
    rt.frame(0.0);
    assert_eq!(rt.state.hovered, [2]);
    assert_eq!(rt.state.active, Some(2));
    rt.pointer_down(x2, y2);
    rt.pointer_up(x2, y2);
    rt.frame(0.0);
    assert_eq!(rt.state.chosen, ["id-2"]);
    assert!(rt.state.composer.focused, "pressing standalone list preserves focus in outside input");

    let (x1, y1) = rt.find("inline-option-id-1").unwrap();
    rt.pointer_down(x1, y1);
    rt.pointer_up(x1, y1);
    rt.frame(0.0);
    assert_eq!(rt.state.chosen, ["id-2"], "disabled option does not fire on_choose");

    // Filtering down to 0 items lands immediately (default animate_filtering = false) with empty state.
    rt.update(|s, _| s.count = 0);
    rt.frame(1.0 / 60.0);
    let empty = find(&rt, "empty").expect("empty state element");
    assert_eq!(empty.opacity, 1.0);
    assert!((empty.rect[3] - 28.0).abs() < 0.5);
}

#[test]
fn auto_row_height_fits_wrapped_multiline_label_and_lower_half_click_keeps_composer_focus() {
    #[derive(Default)]
    struct MultiState {
        composer: TextEdit,
        active: Option<usize>,
        hovered: Vec<usize>,
        chosen: Vec<String>,
    }

    fn multi_view(s: &MultiState, _: &mut Cx<MultiState>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let field = TextInput::new(&s.composer)
            .placeholder("Search…")
            .on_edit(|s: &mut MultiState| &mut s.composer)
            .build(&k)
            .key("composer");
        let items = [
            PopupItem::new("wrapped", "Wrapped custom command").label_with(
                text("A detailed custom command label that wraps onto two lines at 340 pt width without clipping its top or overlapping the next row.")
                    .key("wrapped-label")
                    .font(k.ty.ui_compact)
                    .color(k.c.text_base)
                    .wrap(),
            ),
            PopupItem::new("single", "Single-line command"),
            PopupItem::new("tall", "Fixed 44 pt command").height(44.0),
        ];
        PopupList::new("multiline", "composer")
            .anchored("composer", Side::Bottom, Align::Start, 4.0)
            .width(340.0)
            .max_height(240.0)
            .auto_row_height(true)
            .items(items)
            .active(s.active)
            .on_active(|s: &mut MultiState, i| {
                s.active = Some(i);
                s.hovered.push(i);
            })
            .on_choose(|s: &mut MultiState, id, _| s.chosen.push(id.to_owned()))
            .build(&k, &mut layer);
        root(col().padding(16.0).child(field), layer)
    }

    let mut composer = TextEdit::new("/wr");
    composer.focused = true;
    let mut rt = Runtime::new(
        MultiState { composer, active: Some(1), hovered: Vec::new(), chosen: Vec::new() },
        multi_view,
        (480.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    settle(&mut rt, 1.0 / 60.0, 30);

    let find = |rt: &Runtime<MultiState>, key: &str| {
        rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key))
    };
    let r0 = find(&rt, "multiline-option-wrapped").expect("wrapped option");
    let r1 = find(&rt, "multiline-option-single").expect("single-line option");
    let r2 = find(&rt, "multiline-option-tall").expect("44 pt option");
    let lbl0 = find(&rt, "wrapped-label").expect("wrapped custom label");

    assert!(r0.rect[3] > 28.0, "wrapped row must grow past 28 pt, got {}", r0.rect[3]);
    assert!(
        lbl0.rect[1] >= r0.rect[1] - 0.05 && lbl0.rect[1] + lbl0.rect[3] <= r0.rect[1] + r0.rect[3] + 0.05,
        "wrapped label {:?} must not clip inside row {:?}",
        lbl0.rect,
        r0.rect,
    );
    assert!((r1.rect[3] - 28.0).abs() < 0.5, "single-line row stays 28 pt, got {}", r1.rect[3]);
    assert!((r2.rect[3] - 44.0).abs() < 0.5, "explicit height(44.0) row stays at 44 pt floor, got {}", r2.rect[3]);
    assert!(r0.rect[1] + r0.rect[3] <= r1.rect[1] + 0.05, "row 0 {:?} overlaps row 1 {:?}", r0.rect, r1.rect);
    assert!(r1.rect[1] + r1.rect[3] <= r2.rect[1] + 0.05, "row 1 {:?} overlaps row 2 {:?}", r1.rect, r2.rect);

    // Hover and click the lower half (> 28 pt) of the 44 pt row while keeping composer focus.
    let (x2, y2) = (r2.rect[0] + 20.0, r2.rect[1] + 36.0);
    rt.pointer_move(x2, y2);
    rt.frame(0.0);
    assert_eq!(rt.state.hovered, [2]);
    assert_eq!(rt.state.active, Some(2));
    rt.pointer_down(x2, y2);
    rt.pointer_up(x2, y2);
    rt.frame(0.0);
    assert_eq!(rt.state.chosen, ["tall"]);
    assert!(rt.state.composer.focused, "clicking lower half of tall row must keep composer focused");
    rt.key(KeyEvent { key: Key::Text("ap".into()), mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.composer.text, "/wrap");
}

#[test]
fn virtual_row_heights_with_from_count_scrolls_active_row_and_skips_steady_rescans() {
    use std::cell::Cell;
    use std::rc::Rc;

    struct VirtualState {
        active: Option<usize>,
        version: u64,
        tick: u32,
        row_builds: Rc<Cell<usize>>,
        height_calls: Rc<Cell<usize>>,
    }

    fn virtual_view(s: &VirtualState, _: &mut Cx<VirtualState>) -> El {
        let _tick = s.tick;
        let k = Kit::neutral(true);
        let builds = s.row_builds.clone();
        let list = PopupList::<VirtualState>::new("vlist", "")
            .max_height(168.0)
            .active(s.active)
            .from_count(10_000, move |i| {
                builds.set(builds.get() + 1);
                PopupItem::new(format!("v-{i}"), format!("Entry {i}"))
            })
            .virtual_row_heights(|st: &VirtualState, i| {
                st.height_calls.set(st.height_calls.get() + 1);
                if i % 3 == 0 { 48.0 } else { 28.0 }
            })
            .virtual_row_heights_version(s.version)
            .build_list(&k);
        col().padding(12.0).w(340.0).child(list)
    }

    let row_builds = Rc::new(Cell::new(0));
    let height_calls = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        VirtualState {
            active: Some(0),
            version: 1,
            tick: 0,
            row_builds: row_builds.clone(),
            height_calls: height_calls.clone(),
        },
        virtual_view,
        (420.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    settle(&mut rt, 1.0 / 60.0, 20);

    let find = |rt: &Runtime<VirtualState>, key: &str| {
        rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key))
    };
    assert!(row_builds.get() < 200, "offscreen rows must stay unbuilt (got {})", row_builds.get());
    assert!((find(&rt, "vlist-option-0").unwrap().rect[3] - 48.0).abs() < 0.5);
    assert!((find(&rt, "vlist-option-1").unwrap().rect[3] - 28.0).abs() < 0.5);

    // Steady frame skips 0..10_000 height scan.
    height_calls.set(0);
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert!(height_calls.get() < 200, "steady frame rescanned heights ({} calls)", height_calls.get());

    // Jumping active far down mounts and scrolls row 399 (48 pt) cleanly into the viewport.
    row_builds.set(0);
    rt.update(|s, _| s.active = Some(399));
    settle(&mut rt, 1.0 / 60.0, 20);
    assert!(row_builds.get() < 200, "jumping active must only build nearby window (got {})", row_builds.get());
    let r399 = find(&rt, "vlist-option-399").expect("offscreen variable-height row 399 revealed");
    let vp = find(&rt, "viewport").expect("viewport");
    assert!((r399.rect[3] - 48.0).abs() < 0.5);
    assert!(r399.visible[3] > 0.0);
    assert!(
        r399.rect[1] >= vp.rect[1] - 1.0 && r399.rect[1] + r399.rect[3] <= vp.rect[1] + vp.rect[3] + 1.0,
        "revealed row 399 {:?} must lie inside viewport {:?}",
        r399.rect,
        vp.rect,
    );
}

#[test]
fn popup_content_wrapper_is_a_group_with_no_click_action_and_still_blocks_passthrough() {
    use rune::a11y::Action;
    use rune::rune_json::Value;
    use rune::{PointerButton, TouchPhase, el};

    fn find_a11y<'a>(tree: &'a Value, key: &str) -> Option<&'a Value> {
        if tree["key"] == key {
            return Some(tree);
        }
        tree["children"].as_array()?.iter().find_map(|child| find_a11y(child, key))
    }

    struct Local {
        zone: TextEdit,
        open: bool,
        non_blocking: bool,
        with_chrome: bool,
        web_focus: bool,
        closes: usize,
        behind_clicks: usize,
        behind_secondary: usize,
        header_clicks: usize,
        chosen: Vec<String>,
    }

    fn view(s: &Local, cx: &mut Cx<Local>) -> El {
        if s.web_focus {
            cx.web_focus();
        }
        let k = Kit::neutral(true);
        let mut layers = Vec::new();
        let behind = el()
            .key("behind")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .role("button")
            .label("Behind")
            .on_press(|s: &mut Local| s.behind_clicks += 1)
            .on_secondary_press(|s: &mut Local, _, _| s.behind_secondary += 1);
        let field = TextInput::new(&s.zone)
            .label("Time zone")
            .on_edit(|s: &mut Local| &mut s.zone)
            .build(&k)
            .key("zone");
        let mut popup = PopupList::new("zones", "zone")
            .anchored("zone", Side::Bottom, Align::Start, 4.0)
            .padding(8.0)
            .open(s.open)
            .non_blocking_dismiss(s.non_blocking)
            .label("Time zones")
            .items([
                PopupItem::new("utc", "UTC"),
                PopupItem::divider("sep"),
                PopupItem::new("gmt", "GMT"),
            ])
            .on_choose(|s: &mut Local, id, _| s.chosen.push(id.to_owned()))
            .on_close(|s: &mut Local| {
                s.open = false;
                s.closes += 1;
            });
        if s.with_chrome {
            popup = popup.header(
                rune_kit::Button::new("Clear")
                    .on_press(|s: &mut Local| s.header_clicks += 1)
                    .build(&k)
                    .key("header-clear"),
            );
        }
        popup.build(&k, &mut layers);
        root(col().w_full().h_full().child(behind).child(col().padding(16.0).child(field)), layers)
    }

    for (non_blocking, with_chrome, web_focus) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        let mut zone = TextEdit::new("");
        zone.focused = true;
        let mut rt = Runtime::new(
            Local {
                zone,
                open: true,
                non_blocking,
                with_chrome,
                web_focus,
                closes: 0,
                behind_clicks: 0,
                behind_secondary: 0,
                header_clicks: 0,
                chosen: Vec::new(),
            },
            view,
            (400.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        settle(&mut rt, 1.0 / 60.0, 30);

        let tree = rt.accessibility_json();
        let content = find_a11y(&tree, "zones-content").expect("zones-content in a11y tree");
        assert_eq!(content["role"], "group", "wrapper must read as a group, got {content}");
        assert!(
            content.get("actions").is_none() || content["actions"].is_null(),
            "wrapper must offer no click or focus actions, got {content}",
        );
        assert!(
            find_a11y(&tree, "surface-shield").is_none(),
            "internal surface shield must stay hidden from accessibility",
        );
        assert!(
            !rt.accessibility_action("zones-content", Action::Click, None),
            "assistive Click on wrapper must be refused",
        );

        let mirror: Vec<Value> = rune::rune_json::parse_owned(&rt.a11y_json())
            .expect("valid web mirror json")
            .into_array()
            .expect("web mirror array");
        assert!(
            !mirror.iter().any(|v| v["k"] == "button" && v["t"].as_str().unwrap_or("").is_empty()),
            "web mirror must not emit an unnamed button for PopupList wrapper: {mirror:?}",
        );
        assert!(
            !rt.a11y_json().contains("surface-shield"),
            "surface shield must stay hidden from web mirror",
        );

        let listbox = find_a11y(&tree, "viewport").expect("listbox viewport");
        assert_eq!(listbox["role"], "list-box");
        assert_eq!(listbox["name"], "Time zones");

        let content_rect = rt
            .elements()
            .into_iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some("zones-content"))
            .expect("zones-content element")
            .rect;
        let pad_rect = if with_chrome {
            rt.elements()
                .into_iter()
                .find(|e| !e.exiting && e.key.as_deref() == Some("list"))
                .expect("list element")
                .rect
        } else {
            content_rect
        };
        let sep_pt = rt.find("zones-divider-sep").expect("divider between rows");
        let pad_pt = (pad_rect[0] + 2.0, pad_rect[1] + 2.0);
        let border_pt = if with_chrome {
            (content_rect[0] + 0.5, pad_rect[1] + 2.0)
        } else {
            (content_rect[0] + 0.5, content_rect[1] + 0.5)
        };

        // Primary mouse clicks on padding, border, and between rows keep list open and focused,
        // without reaching the button beneath.
        for (label, (x, y)) in [("padding", pad_pt), ("border", border_pt), ("divider", sep_pt)] {
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.0);
            assert!(rt.state.open, "{label} click closed popup (nb={non_blocking}, chrome={with_chrome})");
            assert_eq!(rt.state.closes, 0, "{label} click fired on_close");
            assert_eq!(rt.state.behind_clicks, 0, "{label} click reached underlying button");
            assert!(rt.state.zone.focused, "{label} click blurred anchor input");
        }

        // Secondary mouse click (right-click) on padding and between rows stays inside.
        for (label, (x, y)) in [("padding", pad_pt), ("divider", sep_pt)] {
            rt.button_down(x, y, PointerButton::Secondary);
            rt.button_up(x, y, PointerButton::Secondary);
            rt.frame(0.0);
            assert!(rt.state.open, "secondary {label} click closed popup");
            assert_eq!(rt.state.behind_secondary, 0, "secondary {label} click reached behind");
        }

        // Touch tap on padding and between rows stays inside and does not reach behind.
        for (id, (x, y)) in [(1u64, pad_pt), (2u64, sep_pt)] {
            rt.touch(id, TouchPhase::Started, x, y, 0.0);
            rt.touch(id, TouchPhase::Ended, x, y, 0.02);
            rt.frame(0.0);
            assert!(rt.state.open, "touch tap {id} closed popup");
            assert_eq!(rt.state.closes, 0);
            assert_eq!(rt.state.behind_clicks, 0, "touch tap {id} reached behind");
        }

        // Interactive header button (when present) and option rows still work above the shield.
        if with_chrome {
            let (hx, hy) = rt.find("header-clear").expect("header button");
            rt.pointer_down(hx, hy);
            rt.pointer_up(hx, hy);
            rt.frame(0.0);
            assert_eq!(rt.state.header_clicks, 1);
            assert!(rt.state.open);
        }

        let (ox, oy) = rt.find("zones-option-gmt").expect("gmt option");
        rt.pointer_down(ox, oy);
        rt.pointer_up(ox, oy);
        rt.frame(0.0);
        assert_eq!(rt.state.chosen, ["gmt"]);
        assert!(rt.state.open);

        // Clicking outside still closes the list.
        rt.pointer_down(390.0, 390.0);
        rt.pointer_up(390.0, 390.0);
        rt.frame(0.0);
        assert!(!rt.state.open, "outside click must close popup");
        assert_eq!(rt.state.closes, 1);
    }
}
