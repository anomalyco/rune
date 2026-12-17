//! Out-of-flow popover surfaces for [`super::Menu`]: the compact group picker trigger, the
//! searchable group/knob menu, and the anchored multi-choice option menu.

use rune::{
    Align, Color, Curve, El, ScrollSpec, Side, TextStyle, Tx, col, edit_access, el, icon, row,
    spacer, text, text_input,
};

use super::{Event, Hit, Menu, choice_anchor_key, group_hits};
use crate::{
    Group, Knobs, Style, icons,
    rows::{CHIP, DIGITS, LABEL, PAD, VALUE},
};

const TAG: TextStyle = TextStyle::new(11.0, 500.0).lh(14.0);
const MENU_ROW_H: f32 = 28.0;
const GROUP_MENU_W: f32 = 280.0;
const GROUP_MENU_MAX_H: f32 = 304.0;
const CHOICE_MENU_MIN_W: f32 = 168.0;
const CHOICE_MENU_MAX_W: f32 = 264.0;
const CHOICE_MENU_MAX_H: f32 = 260.0;

/// Which panel surface hosts the out-of-flow menu overlays.
#[derive(Clone, Copy)]
pub(crate) enum Host<'a> {
    Layer,
    Inline,
    Side(&'a crate::tree::Plan),
}

/// Compact group picker bar at the top of the panel, replacing the horizontal tab row.
/// When `steppers` is true (the floating overlay panel), appends quiet `‹` / `›` buttons beside
/// the selector pill for single-click wrapping between groups.
pub(crate) fn group_picker<S: 'static>(
    k: &Knobs,
    groups: &'static [Group],
    st: Style,
    lens: fn(&mut S) -> &mut Knobs,
    preserve_focus: bool,
    steppers: bool,
) -> El {
    let cur = k.current(groups);
    let open = k.groups_open();
    let label_text = cur.map_or("Pick a part", |g| g.name);
    let under = cur.map(|g| g.under).filter(|u| !u.is_empty() && Some(*u) != cur.map(|g| g.name));
    let dirty = cur.is_some_and(|g| k.can_reset(&g));
    let cur_name = cur.map(|g| g.name);

    let pill = row()
        .key("knobs-group")
        .role("button")
        .label(["Group: ", label_text].concat())
        .expanded(open)
        .preserve_focus_on_press(preserve_focus)
        .h(28.0)
        .pl(PAD)
        .pr(8.0)
        .gap(6.0)
        .center_y()
        .radius(7.0)
        .fill(if open { st.fill_selected } else { st.inset })
        .hover(st.fill_hover)
        .on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            let ret = tx.focused().filter(|_| !tx.text_focused());
            lens(s).step_menu(Event::ToggleGroups {
                groups,
                current: cur_name,
                return_to: ret,
            });
        })
        .child(
            text(label_text)
                .font(CHIP)
                .color(if cur.is_some() { st.fg } else { st.fg3 })
                .truncate_fade()
                .shrink(),
        )
        .children(dirty.then(|| el().key("dirty").w(4.0).h(4.0).radius(2.0).fill(st.fg3)))
        .child(spacer())
        .children(under.map(|u| text(u).font(TAG).color(st.fg3)))
        .child(icon(&icons::CARET_DOWN, 12.0).color(if open { st.fg } else { st.fg3 }));

    if !steppers {
        return pill.w_full();
    }

    let step_btn = |key: &'static str, glyph: &'static rune::Icon, label: &'static str, hint: String, back: bool| {
        row()
            .key(key)
            .role("button")
            .label(label)
            .help(hint)
            .preserve_focus_on_press(true)
            .w(22.0)
            .h(28.0)
            .radius(6.0)
            .center()
            .hover(st.fill_hover)
            .on_press(move |s: &mut S, tx: &mut Tx| {
                tx.instant();
                lens(s).step_group(groups, back);
            })
            .child(icon(glyph, 12.0).color(st.fg3))
    };

    let prev_hint = ["Previous group (", crate::keys::prev_group_keybind().label().as_str(), ")"].concat();
    let next_hint = ["Next group (", crate::keys::next_group_keybind().label().as_str(), ")"].concat();
    row()
        .key("knobs-group-bar")
        .w_full()
        .gap(4.0)
        .center_y()
        .child(pill.grow(1.0).shrink().min_w(0.0))
        .child(
            row()
                .gap(2.0)
                .center_y()
                .child(step_btn("knobs-group-prev", &icons::CARET_LEFT, "Previous group", prev_hint, true))
                .child(step_btn("knobs-group-next", &icons::CARET_RIGHT, "Next group", next_hint, false)),
        )
}

/// Out-of-flow backdrop + anchored menu for whichever popover is currently open.
pub(crate) fn overlays<S: 'static>(
    k: &Knobs,
    groups: &'static [Group],
    st: Style,
    lens: fn(&mut S) -> &mut Knobs,
    host: Host<'_>,
) -> Vec<El> {
    let full_window = !matches!(host, Host::Inline);
    match &k.menu {
        Menu::Closed => Vec::new(),
        Menu::Groups { edit, cursor, return_to } => {
            if matches!(host, Host::Side(_)) || groups.len() <= 1 {
                return Vec::new();
            }
            group_overlay(k, groups, st, lens, edit, *cursor, return_to, full_window)
        }
        Menu::Choice { group, knob, cursor } => {
            if k.current(groups).map(|g| g.name) != Some(group.as_str()) {
                return Vec::new();
            }
            choice_overlay(k, groups, st, lens, group, knob, *cursor, host, full_window)
        }
    }
}

fn backdrop_el<S: 'static>(
    key: &'static str,
    anchor: &str,
    full_window: bool,
    lens: fn(&mut S) -> &mut Knobs,
) -> El {
    let b = el().key(key).role("none");
    let b = if full_window { b.w_full().h_full() } else { b.w(16384.0).h(16384.0) };
    b.anchored_backdrop(anchor)
        .press_on_down()
        .wheel_dismiss_below(true)
        .on_press(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            lens(s).close_menu();
        })
        .on_secondary_press(move |s: &mut S, _, tx: &mut Tx| {
            tx.instant();
            lens(s).close_menu();
        })
}

#[allow(clippy::too_many_arguments)]
fn group_overlay<S: 'static>(
    k: &Knobs,
    groups: &'static [Group],
    st: Style,
    lens: fn(&mut S) -> &mut Knobs,
    edit: &rune::TextEdit,
    cursor: usize,
    return_to: &str,
    full_window: bool,
) -> Vec<El> {
    let hits = group_hits(groups, &edit.text);
    let active_group = k.current(groups).map(|g| g.name);
    let cur = cursor.min(hits.len().saturating_sub(1));

    let backdrop = backdrop_el("knobs-group-backdrop", "knobs-group", full_window, lens);

    let field = text_input(edit, LABEL)
        .key("knobs-group-input")
        .label("Filter groups or knobs")
        .single_line()
        .placeholder("Filter groups or knobs…", st.fg3)
        .color(st.fg)
        .caret(st.fg2, st.fg.alpha(0.22))
        .grow(1.0)
        .min_w(0.0)
        .on_edit(edit_access(move |s: &mut S| lens(s).group_edit_mut()))
        .on_input_key(move |s: &mut S, ev, tx: &mut Tx| lens(s).handle_menu_key(groups, ev, tx))
        .on_input_change(move |s: &mut S, tx: &mut Tx| {
            tx.instant();
            lens(s).step_menu(Event::QueryEdited { groups });
        });

    let search = row()
        .key("knobs-group-search")
        .w_full()
        .h(30.0)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .focus_return(return_to)
        .child(icon(&icons::SEARCH, 13.0).color(st.fg3))
        .child(field)
        .child(text(hits.len().to_string()).font(VALUE).color(st.fg3));

    let mut list = col()
        .key("knobs-group-list")
        .w_full()
        .shrink()
        .min_h(0.0)
        .padding(4.0)
        .gap(1.0)
        .scroll(ScrollSpec { stick_bottom: false });

    if hits.is_empty() {
        list = list.child(
            row()
                .key("knobs-group-empty")
                .w_full()
                .h(MENU_ROW_H)
                .px(8.0)
                .center_y()
                .child(text("No matching groups or knobs").font(LABEL).color(st.fg3)),
        );
    } else {
        for (idx, &hit) in hits.iter().enumerate() {
            let lit = idx == cur;
            let gi = hit.group_index();
            let g = &groups[gi];
            let gname = g.name;
            let row_el = match hit {
                Hit::Group(_) => {
                    let on = active_group == Some(gname);
                    let dirty = k.can_reset(g);
                    let under = (!g.under.is_empty() && g.under != gname).then_some(g.under);
                    row()
                        .key(format!("knobs-group-hit-{idx}"))
                        .role("option")
                        .label(gname)
                        .w_full()
                        .h(MENU_ROW_H)
                        .px(8.0)
                        .gap(6.0)
                        .center_y()
                        .radius(6.0)
                        .fill(if lit { st.fill_hover } else { Color::TRANSPARENT })
                        .hover(st.fill_hover)
                        .child(
                            text(gname)
                                .font(CHIP)
                                .color(if on || lit { st.fg } else { st.fg2 })
                                .truncate_fade()
                                .shrink(),
                        )
                        .children(dirty.then(|| el().key("dirty").w(4.0).h(4.0).radius(2.0).fill(st.fg3)))
                        .child(spacer())
                        .children(under.map(|u| text(u).font(TAG).color(st.fg3)))
                        .child(if on {
                            row().w(16.0).center().child(icon(&icons::CHECK, 12.0).color(st.fg))
                        } else {
                            row()
                                .w(16.0)
                                .justify_end()
                                .child(text(g.knobs.len().to_string()).font(VALUE).color(st.fg3))
                        })
                }
                Hit::Knob(_, ki) => {
                    let d = &g.knobs[ki];
                    row()
                        .key(format!("knobs-group-hit-{idx}"))
                        .role("option")
                        .label([d.title(), " — ", gname].concat())
                        .w_full()
                        .h(MENU_ROW_H)
                        .px(8.0)
                        .gap(6.0)
                        .center_y()
                        .radius(6.0)
                        .fill(if lit { st.fill_hover } else { Color::TRANSPARENT })
                        .hover(st.fill_hover)
                        .child(
                            text(d.title())
                                .font(LABEL)
                                .color(if lit { st.fg } else { st.fg2 })
                                .truncate_fade()
                                .shrink(),
                        )
                        .child(spacer())
                        .child(text(gname).font(TAG).color(st.fg3))
                }
            };
            let row_el = row_el
                .on_hover_change(move |s: &mut S, inside, tx: &mut Tx| {
                    tx.instant();
                    let k = lens(s);
                    if inside {
                        k.step_menu(Event::Hover(idx));
                        k.hover = Some(gname.to_owned());
                    } else if k.hover.as_deref() == Some(gname) {
                        k.hover = None;
                    }
                })
                .on_press(move |s: &mut S, tx: &mut Tx| {
                    tx.instant();
                    if let Some(target) = lens(s).pick_hit(groups, hit) {
                        tx.scroll_into_view(target);
                    }
                });
            list = list.child(row_el);
        }
    }

    let menu = col()
        .key("knobs-group-menu")
        .preserve_focus_on_press(true)
        .w(GROUP_MENU_W)
        .max_h(GROUP_MENU_MAX_H)
        .radius(10.0)
        .fill(st.bg)
        .border_gradient(0.5, st.rim, st.border)
        .shadow(8.0, 24.0, st.shadow)
        .shadow(1.0, 3.0, st.shadow)
        .clip_rounded(10.0)
        .hover_motion_within(Curve::Instant, Curve::Instant)
        .anchored_fit("knobs-group", Side::Bottom, Align::Start, 4.0)
        .anchored_round()
        .key_layer(move |s: &mut S, ev, tx: &mut Tx| lens(s).handle_menu_key(groups, ev, tx))
        .on_hover_change(move |s: &mut S, inside, tx: &mut Tx| {
            if !inside {
                tx.instant();
                lens(s).hover = None;
            }
        })
        .child(search)
        .child(el().key("rule").w_full().h(0.5).fill(st.border))
        .child(list);

    vec![backdrop, menu]
}

#[allow(clippy::too_many_arguments)]
fn choice_overlay<S: 'static>(
    k: &Knobs,
    groups: &'static [Group],
    st: Style,
    lens: fn(&mut S) -> &mut Knobs,
    group: &str,
    knob: &str,
    cursor: usize,
    host: Host<'_>,
    full_window: bool,
) -> Vec<El> {
    let found = groups
        .iter()
        .enumerate()
        .find(|(_, g)| g.name == group)
        .and_then(|(gi, g)| {
            g.knobs
                .iter()
                .enumerate()
                .find(|(_, d)| !d.labels.is_empty() && d.name == knob)
                .map(|(ki, d)| (gi, g.name, ki, *d))
        });
    let Some((gi, gname, ki, d)) = found else {
        return Vec::new();
    };
    if let Host::Side(plan) = host
        && !crate::tree::rows(plan).contains(&crate::tree::Node::Knob(gi, ki))
    {
        return Vec::new();
    }
    let anchor = choice_anchor_key(gi, ki);
    let at = d.choice_index(k.get(&d));
    let settled = k
        .settled
        .as_ref()
        .and_then(|m| m.get(d.name))
        .map(|v| d.choice_index(d.clamp(*v)));
    let cur = cursor.min(d.labels.len().saturating_sub(1));

    let backdrop = backdrop_el("knobs-choice-backdrop", &anchor, full_window, lens);

    let mut list = col()
        .key("knobs-choice-list")
        .w_full()
        .shrink()
        .min_h(0.0)
        .padding(4.0)
        .gap(1.0)
        .scroll(ScrollSpec { stick_bottom: false });

    for (j, &label) in d.labels.iter().enumerate() {
        let on = j == at;
        let lit = j == cur;
        let kname = d.name;
        let item = row()
            .key(format!("knobs-opt-{j}"))
            .role("option")
            .label(label)
            .w_full()
            .h(MENU_ROW_H)
            .px(8.0)
            .gap(8.0)
            .center_y()
            .radius(6.0)
            .fill(if lit { st.fill_hover } else { Color::TRANSPARENT })
            .hover(st.fill_hover)
            .on_hover_change(move |s: &mut S, inside, tx: &mut Tx| {
                tx.instant();
                let k = lens(s);
                if inside {
                    k.step_menu(Event::Hover(j));
                    k.hot = Some(kname.to_owned());
                    k.hot_opt = Some((kname.to_owned(), j));
                } else if k.hot_opt.as_ref().is_some_and(|(n, o)| *n == kname && *o == j) {
                    k.hot_opt = None;
                }
            })
            .on_press(move |s: &mut S, tx: &mut Tx| {
                tx.instant();
                let k = lens(s);
                k.change(&d, d.choice_value(j));
                if k.group.as_deref() != Some(gname) {
                    k.group = Some(gname.to_owned());
                }
                k.cursor = ki;
                k.at = Some(crate::tree::Node::Knob(gi, ki));
                k.kbd = true;
                k.close_menu();
            })
            .child(
                text(label)
                    .font(CHIP)
                    .color(if on || lit { st.fg } else { st.fg2 })
                    .truncate_fade()
                    .shrink(),
            )
            .child(spacer())
            .children((settled == Some(j)).then(|| el().key("current").w(4.0).h(4.0).radius(2.0).fill(st.fg3)))
            .child(if on {
                row().w(14.0).center().child(icon(&icons::CHECK, 12.0).color(st.fg))
            } else if j < 9 {
                row()
                    .w(14.0)
                    .justify_end()
                    .child(text(DIGITS[j]).font(VALUE).color(st.fg3))
            } else {
                el().w(14.0)
            });
        list = list.child(item);
    }

    let menu = col()
        .key("knobs-choice-menu")
        .preserve_focus_on_press(true)
        .min_w(CHOICE_MENU_MIN_W)
        .max_w(CHOICE_MENU_MAX_W)
        .max_h(CHOICE_MENU_MAX_H)
        .radius(10.0)
        .fill(st.bg)
        .border_gradient(0.5, st.rim, st.border)
        .shadow(8.0, 24.0, st.shadow)
        .shadow(1.0, 3.0, st.shadow)
        .clip_rounded(10.0)
        .hover_motion_within(Curve::Instant, Curve::Instant)
        .anchored_fit(&anchor, Side::Bottom, Align::End, 4.0)
        .anchored_round()
        .key_layer(move |s: &mut S, ev, tx: &mut Tx| lens(s).handle_menu_key(groups, ev, tx))
        .child(list);

    vec![backdrop, menu]
}
