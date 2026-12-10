use std::borrow::Cow;

use rune::{Cx, El, GrowthSpec, ScrollSpec, TextEdit, TextStyle, Tx, col, el, row, text};
use rune_kit::{
    Badge, BadgeVariant, Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit,
    ScrollBar, SegmentedControl, TextInput,
};
use rune_theme_opencode::icons as ic;

use super::{Appearance, ThemeChoice, filtered_stories, format_story_label, select_story, step_story, sync_color_scheme};
use crate::{G, stories};

fn h_rule(key: &str, k: &Kit) -> El {
    el().key(key).w_full().h(1.0).fill(k.c.border_weak).a11y_hidden()
}

fn v_rule(key: &str, k: &Kit) -> El {
    el().key(key).w(1.0).h_full().fill(k.c.border_weak).a11y_hidden()
}

/// Renders the interactive explorer shell around the gallery body.
pub fn view(s: &G, cx: &mut Cx<G>, k: &'static Kit, dark: bool, overlays: &mut Vec<El>) -> El {
    sync_color_scheme(dark);
    let [top, right, bottom, left] = cx.safe_area();
    let bottom = bottom.max(cx.keyboard_inset());
    let width = cx.layout_size("explorer-root").map_or(1120.0, |[w, _]| w);
    let compact = width < 820.0;

    let body = stories::render(s, k, overlays);
    let bar = topbar(s, k, compact);
    let stage = stage_view(s, k, body);

    let mut content = row().key("explorer-body").w_full().grow(1.0).min_h(0.0);
    if s.sidebar_open {
        content = content.child(sidebar(s, k, compact)).child(v_rule("explorer-sidebar-rule", k));
    }
    content = content.child(stage);

    col()
        .key("explorer-root")
        .w_full()
        .h_full()
        .pt(top)
        .pr(right)
        .pb(bottom)
        .pl(left)
        .fill(k.c.page)
        .child(bar)
        .child(h_rule("explorer-topbar-rule", k))
        .child(content)
}

fn topbar(s: &G, k: &'static Kit, compact: bool) -> El {
    let sidebar_icon = if s.sidebar_open { &ic::SIDEBAR_ACTIVE } else { &ic::SIDEBAR };
    let toggle = IconButton::new(sidebar_icon)
        .label(if s.sidebar_open { "Hide sidebar" } else { "Show sidebar" })
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .on_press(|s: &mut G| s.sidebar_open = !s.sidebar_open)
        .build(k)
        .key("explorer-sidebar-toggle");

    let brand = row()
        .key("explorer-brand")
        .gap(8.0)
        .center_y()
        .child(
            text("Rune Components")
                .font(TextStyle::new(14.0, 600.0).lh(20.0))
                .color(k.c.text_base),
        )
        .child(
            Badge::new(format!("{}", stories::STORIES.len()))
                .variant(BadgeVariant::Subtle)
                .build(k)
                .key("explorer-total-badge"),
        );

    let appearance = SegmentedControl::new(&["System", "Light", "Dark"], Some(s.appearance.index()))
        .label("Appearance")
        .on_pick(|s: &mut G, i: usize, _: &mut Tx| {
            s.appearance = Appearance::from_index(i);
        })
        .build(k)
        .key("explorer-appearance");

    let kit_picker = SegmentedControl::new(
        &["OpenCode", "Neutral", "Palette"],
        Some(ThemeChoice::from_state(s).index()),
    )
    .label("Theme kit")
    .on_pick(|s: &mut G, i: usize, _: &mut Tx| {
        ThemeChoice::from_index(i).apply(s);
    })
    .build(k)
    .key("explorer-kit");

    let reduced = Button::new(if s.reduced { "Reduced" } else { "Motion" })
        .variant(if s.reduced { ButtonVariant::Contrast } else { ButtonVariant::Ghost })
        .control_size(ControlSize::Small)
        .on_press(|s: &mut G| s.reduced = !s.reduced)
        .build(k)
        .key("explorer-reduced");

    let home = row()
        .key("explorer-home")
        .href("/rune/")
        .h(28.0)
        .px(10.0)
        .radius(k.radius.sm)
        .center_y()
        .hover(k.c.hover)
        .child(text("Rune ↗").font(k.ty.ui_compact).color(k.c.text_muted));

    let mut controls = row()
        .key("explorer-controls")
        .gap(8.0)
        .center_y()
        .flex_wrap()
        .child(appearance)
        .child(kit_picker);
    if !compact {
        controls = controls.child(reduced).child(home);
    }

    row()
        .key("explorer-topbar")
        .role("banner")
        .w_full()
        .min_h(52.0)
        .px(12.0)
        .py(8.0)
        .gap(12.0)
        .center_y()
        .justify_between()
        .flex_wrap()
        .fill(k.c.layer_01)
        .child(row().key("explorer-left").gap(8.0).center_y().child(toggle).child(brand))
        .child(controls)
}

fn sidebar(s: &G, k: &'static Kit, compact: bool) -> El {
    let matches = filtered_stories(&s.search.text);
    let match_count = matches.len();
    let total = stories::STORIES.len();
    let has_query = !s.search.text.trim().is_empty();

    let mut search_bar = row()
        .key("explorer-search-row")
        .w_full()
        .gap(6.0)
        .center_y()
        .child(
            col().key("explorer-search-box").w(0.0).grow(1.0).min_w(0.0).child(
                TextInput::new(&s.search)
                    .placeholder("Filter stories…")
                    .on_edit(|s: &mut G| &mut s.search)
                    .build(k)
                    .w_full()
                    .key("explorer-search"),
            ),
        );
    if has_query {
        search_bar = search_bar.child(
            IconButton::new(&ic::CLOSE_SMALL)
                .label("Clear filter")
                .variant(IconButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|s: &mut G| {
                    s.search = TextEdit::new("");
                })
                .build(k)
                .key("explorer-search-clear"),
        );
    }

    let all_active = s.story == "index";
    let all_row = row()
        .key("explorer-story-all")
        .role("button")
        .label("All stories")
        .focusable(true)
        .w_full()
        .h(32.0)
        .px(10.0)
        .radius(k.radius.sm)
        .center_y()
        .justify_between()
        .fill(if all_active { k.c.layer_02 } else { rune::Color::TRANSPARENT })
        .hover(k.c.hover)
        .on_press(|s: &mut G| select_story(s, "index"))
        .child(
            text("All stories")
                .font(TextStyle::new(13.0, if all_active { 600.0 } else { 500.0 }).lh(18.0))
                .color(if all_active { k.c.text_base } else { k.c.text_muted }),
        )
        .child(text(format!("{total}")).font(k.ty.small).color(k.c.text_faint));

    let list_body = if matches.is_empty() {
        col()
            .key("explorer-empty")
            .w_full()
            .padding(16.0)
            .gap(4.0)
            .child(text("No matching stories").font(k.ty.ui_compact).color(k.c.text_muted))
            .child(
                text("Try button, dialog, markdown, table, or diff.")
                    .font(k.ty.small)
                    .color(k.c.text_faint)
                    .wrap(),
            )
    } else {
        col().key("explorer-story-rows").w_full().gap(2.0).growth(GrowthSpec::default()).virtual_rows(
            match_count,
            32.0,
            {
                let matches = matches.clone();
                move |_: &G, i| Cow::Owned(format!("explorer-story-{}", matches[i]))
            },
            move |s: &G, i| {
                let id = matches[i];
                let active = s.story == id;
                let label = format_story_label(id);
                row()
                    .key(format!("explorer-story-{id}"))
                    .role("button")
                    .label(id)
                    .focusable(true)
                    .w_full()
                    .h(30.0)
                    .px(10.0)
                    .radius(k.radius.sm)
                    .center_y()
                    .fill(if active { k.c.layer_02 } else { rune::Color::TRANSPARENT })
                    .hover(k.c.hover)
                    .on_press(move |s: &mut G| select_story(s, id))
                    .child(
                        text(label)
                            .font(TextStyle::new(12.5, if active { 600.0 } else { 400.0 }).lh(18.0))
                            .color(if active { k.c.text_base } else { k.c.text_muted })
                            .single_line(),
                    )
            },
        )
    };

    let mut header = col()
        .key("explorer-sidebar-head")
        .w_full()
        .padding(10.0)
        .gap(8.0)
        .child(search_bar)
        .child(all_row);
    if has_query {
        header = header.child(
            text(format!("{match_count} of {total} stories"))
                .key("explorer-match-count")
                .font(k.ty.small)
                .color(k.c.text_faint)
                .px(4.0),
        );
    }

    let list_scroll = col()
        .key("explorer-list-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(8.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(list_body)
        .scroll_bar(k);

    col()
        .key("explorer-sidebar")
        .role("navigation")
        .label("Component stories")
        .w(if compact { 220.0 } else { 268.0 })
        .h_full()
        .fill(k.c.layer_01)
        .child(header)
        .child(h_rule("explorer-sidebar-head-rule", k))
        .child(list_scroll)
}

fn stage_view(s: &G, k: &'static Kit, body: El) -> El {
    if s.story == "index" {
        return col()
            .key("explorer-stage")
            .role("main")
            .label("Component gallery")
            .w(0.0)
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .fill(k.c.page)
            .child(body);
    }

    let prev = IconButton::new(&ic::CHEVRON_LEFT)
        .label("Previous story")
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .on_press(|s: &mut G| step_story(s, -1))
        .build(k)
        .key("explorer-prev");

    let next = IconButton::new(&ic::CHEVRON_RIGHT)
        .label("Next story")
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .on_press(|s: &mut G| step_story(s, 1))
        .build(k)
        .key("explorer-next");

    let all_btn = Button::new("All stories")
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .on_press(|s: &mut G| select_story(s, "index"))
        .build(k)
        .key("explorer-back-all");

    let story_header = row()
        .key("explorer-story-header")
        .w_full()
        .px(24.0)
        .py(10.0)
        .gap(12.0)
        .center_y()
        .justify_between()
        .child(
            row()
                .key("explorer-story-meta")
                .gap(10.0)
                .center_y()
                .child(
                    text(format_story_label(s.story))
                        .font(TextStyle::new(14.0, 600.0).lh(20.0))
                        .color(k.c.text_base),
                )
                .child(
                    text(s.story)
                        .font(TextStyle::new(12.0, 400.0).lh(16.0).mono())
                        .color(k.c.text_faint),
                ),
        )
        .child(
            row()
                .key("explorer-story-nav")
                .gap(4.0)
                .center_y()
                .child(prev)
                .child(next)
                .child(all_btn),
        );

    let canvas_scroll = col()
        .key("explorer-stage-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(28.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(body)
        .scroll_bar(k);

    col()
        .key("explorer-stage")
        .role("main")
        .label(s.story)
        .w(0.0)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(k.c.page)
        .child(story_header)
        .child(h_rule("explorer-story-header-rule", k))
        .child(canvas_scroll)
}
