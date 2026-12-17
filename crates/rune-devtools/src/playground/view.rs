//! The playground's window: the bar, the sidebar of stories, the stage and the side column.

use std::fmt::Write as _;

use super::*;

impl<S: 'static> Live<S> {
    /// Whether the app's own appearance (and the playground chrome) is dark.
    #[doc(hidden)] pub fn app_dark(&self, app: &S, system_dark: bool) -> bool {
        self.stage.app_dark.map_or(system_dark, |dark| dark(app))
    }

    /// The `Env` the open stage's view is built with (a scene's, a story's, or a page's), or
    /// `None` while the playground is closed.
    #[doc(hidden)] pub fn stage_env(&self, app: &S, env: crate::Env) -> Option<crate::Env> {
        if !self.core.open { return None; }
        let dark = self.app_dark(app, env.system_dark);
        Some(self.core.stage_env(env, dark))
    }

    /// The window's root: the app's view above the bar, or the playground around its stage.
    /// Reached through `Live::view`.
    #[doc(hidden)] pub fn compose(&self, app: &S, view: fn(&S, &mut Cx<S>) -> El, cx: &mut Cx<S>, viewport: (f32, f32)) -> El {
        let dark = self.app_dark(app, cx.system_dark());
        if !self.core.open {
            if !self.core.bar { return call(view, app, cx); }
            let root = call(view, app, cx);
            return self.core.closed_view(root, dark, viewport);
        }
        let env = self.core.stage_env(cx.env(), dark);
        let stage_size = self.core.stage_size(viewport);
        let content = self.stage_content(app, view, cx, env, stage_size);
        let side_slot = self.side_slot(app, cx);
        // A page can set its own preference while building the stage. Keep
        // the preview override authoritative after the nested contexts merge.
        if self.core.reduce_motion { cx.reduced_motion(true); }
        cx.time_scale(self.core.time.composed_scale());
        let chrome = Chrome {
            accent: cx.accent(),
            focus_color: cx.focus_color(),
            titlebar_inset: cx.titlebar_inset(),
            chrome_insets: cx.chrome_insets(),
        };
        self.core.open_view(content, side_slot, chrome, dark, viewport)
    }

    fn stage_content(&self, app: &S, view: fn(&S, &mut Cx<S>) -> El, cx: &mut Cx<S>, env: crate::Env, stage_size: (f32, f32)) -> Option<El> {
        if let Some(scene) = self.scene() {
            return Some(self.nested(cx, env, stage_size, |c| call(view, &scene.state, c)));
        }
        if let Some(page) = self.live_page() {
            return Some(self.nested(cx, env, stage_size, |c| page(app, c)));
        }
        if self.core.own().is_some() {
            let mut unit = cx.retype::<()>();
            let root = self.core.own_stage_view(env, stage_size, &mut unit);
            cx.absorb(unit);
            return root;
        }
        None
    }

    /// The app's controls for the open story, from `Playground::side` or `Story::side` (or
    /// their `side_keys`), acting on its stage state.
    fn side_slot(&self, app: &S, cx: &mut Cx<S>) -> Option<El> {
        if let Some(scene) = self.scene() {
            let (_, view) = self.stage.sides.iter().find(|(s, _)| *s == self.core.selected)?;
            let mut stage = cx.retype::<S>();
            stage.time_scale(self.core.time.story_scale());
            let root = match view {
                Side::Stage(view) => view(&scene.state, &mut stage),
                Side::Real(view) => view(&scene.state, app, &mut stage),
                Side::Keys(view, _) => view(&scene.state, self.core.side_active(), &mut stage),
            };
            self.core.time.set_story_scale(stage.core.time_scale);
            cx.absorb(stage);
            return Some(root);
        }
        if self.core.own().is_some() {
            let mut unit = cx.retype::<()>();
            let root = self.core.own_side_view(&mut unit);
            cx.absorb(unit);
            return root;
        }
        None
    }

    /// Runs a stage view of the app's own type with the stage's appearance and motion.
    fn nested(&self, cx: &mut Cx<S>, env: crate::Env, stage_size: (f32, f32), f: impl FnOnce(&mut Cx<S>) -> El) -> El {
        let mut stage = cx.retype::<S>();
        stage.set_env(env);
        stage.set_window_size(stage_size);
        stage.clear_chrome();
        if self.core.reduce_motion { stage.reduced_motion(true); }
        stage.time_scale(self.core.time.story_scale());
        let root = f(&mut stage);
        self.core.time.set_story_scale(stage.core.time_scale);
        cx.absorb(stage);
        root
    }
}

/// Window chrome metrics read from `Cx` for building the non-generic playground UI.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct Chrome {
    accent: Color,
    focus_color: Color,
    titlebar_inset: f32,
    chrome_insets: crate::ChromeInsets,
}

impl LiveCore {
    #[doc(hidden)] pub fn closed_view(&self, root: El, dark: bool, viewport: (f32, f32)) -> El {
        let t = tok::theme(dark);
        // Laid out as the root of a window BAR shorter, as the runtime sizes a root. The
        // runtime finds the root's handlers on it here (`Runtime::app_root`).
        col().key("playground-closed").w(viewport.0).h(viewport.1)
            .child(root.w(viewport.0).h((viewport.1 - BAR).max(0.0)))
            .child(self.bar_view(t))
    }

    #[doc(hidden)] pub fn stage_env(&self, mut env: crate::Env, dark: bool) -> crate::Env {
        env.system_dark = self.dark.unwrap_or(dark);
        env
    }

    #[doc(hidden)] pub fn stage_size(&self, viewport: (f32, f32)) -> (f32, f32) {
        let (sidebar_w, side_w) = self.widths(viewport.0);
        let area = ((viewport.0 - sidebar_w - side_w - 2.0).max(0.0), viewport.1);
        let frame = self.frame();
        let preset = self.size.checked_sub(1).and_then(|i| self.sizes.get(i)).map(|(_, size)| *size);
        let layout = self.layout();
        let (w, h) = if layout == Stage::Fill { area } else { frame.or(preset).unwrap_or(area) };
        if layout == Stage::Scroll { ((w - 2.0 * SCROLL_MARGIN).max(0.0), h) } else { (w, h) }
    }

    #[doc(hidden)] pub fn own_stage_view(&self, env: crate::Env, stage_size: (f32, f32), unit: &mut Cx<()>) -> Option<El> {
        let (own, stage) = self.own()?;
        unit.set_env(env);
        unit.set_window_size(stage_size);
        unit.clear_chrome();
        if self.reduce_motion { unit.reduced_motion(true); }
        unit.time_scale(self.time.story_scale());
        let root = own.view(stage, unit);
        self.time.set_story_scale(unit.core.time_scale);
        Some(root)
    }

    #[doc(hidden)] pub fn own_side_view(&self, unit: &mut Cx<()>) -> Option<El> {
        let (own, stage) = self.own()?;
        unit.time_scale(self.time.story_scale());
        let root = own.side(stage, self.side_active(), unit);
        self.time.set_story_scale(unit.core.time_scale);
        root
    }

    #[doc(hidden)] pub fn open_view(&self, content: Option<El>, side_slot: Option<El>, chrome: Chrome, dark: bool, viewport: (f32, f32)) -> El {
        let t = tok::theme(dark);
        let (sidebar_w, side_w) = self.widths(viewport.0);
        let stage_w = (viewport.0 - sidebar_w - side_w - 2.0).max(0.0);
        let stage = self.stage_frame(content, (stage_w, viewport.1), t, dark);
        let stage = match self.region() {
            // The stage has no selection to colour, so a ring inside its edge shows it has the
            // keyboard. It takes no input, so presses reach the story under it.
            Region::Stage => stage.child(el().key("playground-stage-ring").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).border(2.0, chrome.focus_color)),
            _ => stage,
        };
        let side = self.side(side_slot, chrome, t, dark, side_w, viewport.1);
        row().key("playground").w(viewport.0).h(viewport.1).fill(t.bg)
            .child(self.sidebar(t, dark, chrome.accent, chrome.titlebar_inset, sidebar_w, viewport.1))
            .child(el().w(1.0).h(viewport.1).fill(t.separator))
            .child(stage)
            .child(el().w(1.0).h(viewport.1).fill(t.separator))
            .child(side)
            .child(self.sidebar_edge(sidebar_w, viewport))
            .child(self.side_edge(side_w, viewport))
    }

    fn bar_view(&self, t: Theme) -> El {
        let mut summary = String::with_capacity(32);
        match self.order.len() {
            0 => {}
            1 => summary.push_str("1 story"),
            n => {
                write!(summary, "{n} stories").ok();
            }
        }
        if let Some(shortcut) = &self.shortcut {
            if !summary.is_empty() {
                summary.push_str(" · ");
            }
            write_keycaps(shortcut, &mut summary);
        }
        let open = row().key("playground-open").h(20.0).ml(4.0).px(6.0).gap(6.0).center_y().radius(radius::SM - 1.0)
            .hover(t.hover).press(t.press)
            .child(icon(&GRID, 12.0).color(t.text_secondary))
            .child(text("Playground").font(type_::LABEL).color(t.text_secondary))
            .role("button").label("Open the playground")
            .on_press(|_: &mut Controls, tx: &mut Tx| tx.open_playground());
        col().w_full().h(BAR).fill(t.bg)
            .child(el().w_full().h(1.0).fill(t.separator))
            .child(
                row().w_full().h(BAR - 1.0).center_y().justify_between()
                    .child(open)
                    .child(text(summary).font(type_::LABEL).color(t.text_secondary).pr(10.0)),
            )
    }

    /// Along the sidebar's foot: the stage's size, motion and appearance.
    #[doc(hidden)] pub fn stage_controls(&self, t: Theme, window_dark: bool, sidebar_w: f32) -> El {
        let dark = self.dark.unwrap_or(window_dark);
        let (glyph, appearance) = if dark { (&MOON, "Dark appearance") } else { (&SUN, "Light appearance") };
        let theme = icon_button(t, "playground-theme", glyph, appearance, false, window_dark, Request::Dark(!dark));
        let reduce = icon_button(t, "playground-reduce-motion", &MOTION, "Reduce Motion", self.reduce_motion, window_dark, Request::ReduceMotion(!self.reduce_motion));
        let sizes = (!self.sizes.is_empty()).then(|| self.size_menu(t));
        row().key("playground-stage-controls").w(sidebar_w).h(HEADER).px(8.0).gap(2.0).center_y()
            .children(sizes)
            .child(spacer())
            .children(self.time_controls(t, window_dark))
            .child(reduce)
            .child(theme)
    }

    /// The stage's size: the window's room or a preset, from a pop-up menu (a press steps
    /// through them where there's no native one).
    fn size_menu(&self, t: Theme) -> El {
        let current = self.size.checked_sub(1).and_then(|i| self.sizes.get(i)).map_or("Window", |(n, _)| *n);
        let options: Vec<(String, String)> = std::iter::once(("0".to_owned(), "Window".to_owned()))
            .chain(self.sizes.iter().enumerate().map(|(i, (n, (w, h)))| ((i + 1).to_string(), format!("{n}  {w}×{h}"))))
            .collect();
        let (size, count) = (self.size, self.sizes.len() + 1);
        row().key("playground-size").h(CONTROL).pl(8.0).pr(4.0).gap(2.0).center_y().radius(radius::SM).shrink()
            .hover(t.hover).press(t.press)
            .child(text(current).font(type_::LABEL).color(t.text).truncate())
            .child(icon(&CHEVRON_DOWN, 16.0).color(t.text_secondary))
            .role("button").label("Stage size")
            .on_press(move |_: &mut Controls, tx: &mut Tx| {
                if !rune_runtime::runtime::host_hooks::popup_menu_supported() {
                    tx.cold_mut().playground.push(Request::Size((size + 1) % count));
                    return;
                }
                let menu = rune_el::popup_menu::PopupMenu::picker(options.clone(), &size.to_string());
                tx.popup_menu(menu, "playground-size", |_: &mut Controls, picked, tx| {
                    if let Some(i) = picked.and_then(|id| id.parse().ok()) { tx.cold_mut().playground.push(Request::Size(i)); }
                });
            })
    }

    /// The column right of the stage: the story's group and name, the app's controls for it,
    /// its triggers, and a key hint.
    fn side(&self, side_slot: Option<El>, chrome: Chrome, t: Theme, dark: bool, side_w: f32, height: f32) -> El {
        let i = self.selected;
        let title = (i < self.count()).then(|| {
            col().key("playground-title").px(4.0).gap(2.0)
                .child(text(self.group(i).replace('/', " › ")).font(type_::SECTION).color(t.text_secondary).truncate())
                .child(text(self.name(i)).font(type_::TITLE).color(t.text).truncate())
        });
        // Keyed by story, not generation, so a replay keeps the keyboard on the control it's on.
        let slot = side_slot.map(|slot| {
            let slot = el().key(format!("playground-slot-{i}")).w_full().child(slot);
            // Its view marks what the keys move, so no ring.
            if self.side_keys() { slot.focusable(true).no_focus_ring() } else { slot }
        });
        let variants = self.variants();
        let at = self.variant_at();
        // The control the keyboard is on takes the accent, as the list's selection does while
        // the list has it; the picked variant stays grey.
        let on_fill = super::list::focused(chrome.accent);
        let picker = (!variants.is_empty()).then(|| {
            col().key("playground-variants").w_full().padding(4.0).gap(2.0).radius(radius::LG).fill(t.card).outline(1.0, 0.0, t.card_border)
                .children(variants.iter().enumerate().take(9).map(|(n, &name)| {
                    let on = n == at;
                    row().key(format!("playground-variant-{n}")).w_full().h(ROW).px(4.0).gap(8.0).center_y().radius(radius::MD)
                        .fill(if on { selected(t, dark) } else { Color::TRANSPARENT })
                        .focusable(true).focus_highlight(on_fill).press(t.press)
                        .child(keycap(t, &(n + 1).to_string()))
                        .child(text(name).font(type_::BODY).color(if on { t.text } else { t.text_secondary }).truncate())
                        .role("button").label(name)
                        .on_press(move |_: &mut Controls, tx: &mut Tx| tx.cold_mut().playground.push(Request::Variant(n)))
                }))
        });
        let triggers = self.triggers();
        let card = (!triggers.is_empty()).then(|| {
            col().key("playground-triggers").w_full().padding(4.0).gap(2.0).radius(radius::LG).fill(t.card).outline(1.0, 0.0, t.card_border)
                .children(triggers.iter().map(|&(key, label)| {
                    let request = if key == 'r' { Request::Replay } else { Request::Trigger(key) };
                    row().key(format!("playground-trigger-{key}")).w_full().h(ROW).px(4.0).gap(8.0).center_y().radius(radius::MD)
                        .focusable(true).focus_highlight(on_fill).press(t.press)
                        .child(keycap(t, &cap(key)))
                        .child(text(label).font(type_::BODY).color(t.text).truncate())
                        .role("button").label(label)
                        .on_press(move |_: &mut Controls, tx: &mut Tx| tx.cold_mut().playground.push(request.clone()))
                }))
        });
        let hint = self.hint(variants.len(), slot.is_some() || !variants.is_empty() || !triggers.is_empty());
        // The Windows caption buttons sit over the column's top.
        let insets = chrome.chrome_insets;
        let under_caption = if insets.trailing > 0.0 { insets.height } else { 0.0 };
        col().key("playground-side").w(side_w).h(height).px(12.0).pt(12.0 + under_caption).pb(12.0).gap(12.0)
            .children(title)
            .children(slot)
            .children(picker)
            .children(card)
            .child(spacer())
            .child(text(hint).key("playground-hint").font(type_::SECTION).color(t.text_secondary).px(4.0).wrap())
    }

    /// The keys of the column that has the keyboard, under the side column.
    fn hint(&self, variants: usize, controls: bool) -> String {
        // No-break spaces keep each part whole when the hint wraps.
        match self.region() {
            Region::List if controls => {
                "↑↓\u{a0}stories\u{a0}· ←→\u{a0}groups\u{a0}· /\u{a0}filter\u{a0}· Tab\u{a0}controls\u{a0}· Esc\u{a0}back".to_owned()
            }
            Region::List => {
                "↑↓\u{a0}stories\u{a0}· ←→\u{a0}groups\u{a0}· /\u{a0}filter\u{a0}· Esc\u{a0}back".to_owned()
            }
            Region::Side => match variants.min(9) {
                0 => "↑↓\u{a0}controls\u{a0}· Esc\u{a0}stories".to_owned(),
                1 => "↑↓\u{a0}controls\u{a0}· 1\u{a0}variant\u{a0}· Esc\u{a0}stories".to_owned(),
                n => format!("↑↓\u{a0}controls\u{a0}· 1–{n}\u{a0}variants\u{a0}· Esc\u{a0}stories"),
            },
            Region::Stage => "Keys go to the story\u{a0}· Esc\u{a0}stories".to_owned(),
        }
    }

    fn stage_frame(&self, content: Option<El>, area: (f32, f32), t: Theme, dark: bool) -> El {
        let stage_dark = self.dark.unwrap_or(dark);
        let frame = self.frame();
        let preset = self.size.checked_sub(1).and_then(|i| self.sizes.get(i)).map(|(_, size)| *size);
        let layout = self.layout();
        let (w, h) = if layout == Stage::Fill { area } else { frame.or(preset).unwrap_or(area) };
        let inner = tok::theme(stage_dark);
        let content = content.unwrap_or_else(|| {
            col().center().child(text("Add scenes to AppSpec::scenes, or stories to the playground").font(type_::BODY).color(inner.text_secondary))
        });
        let key = format!("playground-stage-{}", self.generation);
        let stage = match layout {
            // A scroll measures its first child, so the margin goes on a column around the content.
            Stage::Scroll => col().key(key).w(w).h(h).scroll(ScrollSpec { stick_bottom: false })
                .child(col().key("playground-margin").w(w).padding(SCROLL_MARGIN).child(content.w((w - 2.0 * SCROLL_MARGIN).max(0.0)))),
            // Sized as a window sizes its root.
            _ => el().key(key).w(w).h(h).child(content.w(w).h(h)),
        };
        let stage = match (layout, frame, preset) {
            (Stage::Fill, _, _) => stage,
            // An overlay's clear parts stay clear.
            (_, Some(_), _) => stage.border(1.0, t.text_secondary.alpha(0.35)).border_dash(4.0, 3.0),
            (_, None, Some(_)) => stage.outline(1.0, 0.0, inner.separator),
            (_, None, None) => stage,
        };
        col().w(area.0).h(area.1).center().fill(inner.bg).clip_rounded(0.0).child(stage)
    }
}

/// A selected row's fill, a step stronger in dark mode where the track is faint.
#[doc(hidden)] pub fn selected(t: Theme, dark: bool) -> Color {
    if dark { t.control_off } else { t.control_track }
}

/// Text a step quieter than secondary: the list's counts and motion marks.
#[doc(hidden)] pub fn tertiary(t: Theme) -> Color {
    t.text_secondary.mix(t.bg, 0.45)
}

/// A key's cap beside its control in the side column.
fn keycap(t: Theme, key: &str) -> El {
    row().key("cap").h(20.0).min_w(22.0).px(6.0).center().radius(radius::SM - 2.0).fill(t.control_track)
        .child(text(key.to_owned()).font(type_::LABEL).color(t.text))
}

/// A trigger's key as its cap shows it.
fn cap(key: char) -> String {
    if key == ' ' { "Space".into() } else { key.to_ascii_uppercase().to_string() }
}

/// Writes a shortcut as the bar shows it: "⇧⌘D", or "Ctrl+Shift+D" off macOS. Its menu item and
/// the window both match the character, so this is the key on every layout.
fn write_keycaps(shortcut: &Shortcut, out: &mut String) {
    let sep = if cfg!(target_os = "macos") { "" } else { "+" };
    for (i, cap) in shortcut.menu_keycaps().iter().enumerate() {
        if i > 0 {
            out.push_str(sep);
        }
        out.push_str(cap);
    }
}

/// A quiet square button showing `glyph`, named by `label` in its tooltip; `on` fills it as the
/// list's selection is filled.
#[doc(hidden)] pub fn icon_button(t: Theme, key: &str, glyph: &'static Icon, label: &str, on: bool, dark: bool, request: Request) -> El {
    row().key(key.to_owned()).size(CONTROL, CONTROL).center().radius(radius::SM)
        .fill(if on { selected(t, dark) } else { Color::TRANSPARENT })
        .hover(if on { selected(t, dark) } else { t.hover }).press(t.press)
        .child(icon(glyph, 16.0).color(if on { t.text } else { t.text_secondary }))
        .role("button").label(label.to_owned()).help(label.to_owned())
        .on_press(move |_: &mut Controls, tx: &mut Tx| tx.cold_mut().playground.push(request.clone()))
}

#[doc(hidden)] pub static CHEVRON_LEFT: Icon = Icon {
    name: "playground-chevron-left",
    view: 16.0,
    body: r#"<path d="M9.5 4L5.5 8L9.5 12" stroke="currentColor" stroke-width="1.5" fill="none" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

static GRID: Icon = Icon {
    name: "playground-grid",
    view: 12.0,
    body: r#"<rect x="1" y="1" width="4" height="4" rx="1" fill="currentColor"/><rect x="7" y="1" width="4" height="4" rx="1" fill="currentColor"/><rect x="1" y="7" width="4" height="4" rx="1" fill="currentColor"/><rect x="7" y="7" width="4" height="4" rx="1" fill="currentColor"/>"#,
};

#[doc(hidden)] pub static CHEVRON_RIGHT: Icon = Icon {
    name: "playground-chevron-right",
    view: 16.0,
    body: r#"<path d="M6.75 5L9.75 8L6.75 11" stroke="currentColor" stroke-width="1.5" fill="none" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

#[doc(hidden)] pub static CHEVRON_DOWN: Icon = Icon {
    name: "playground-chevron-down",
    view: 16.0,
    body: r#"<path d="M5 6.75L8 9.75L11 6.75" stroke="currentColor" stroke-width="1.5" fill="none" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

static SUN: Icon = Icon {
    name: "playground-sun",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="2.75" stroke="currentColor" stroke-width="1.5" fill="none"/><path d="M8 1.75V3M8 13V14.25M1.75 8H3M13 8H14.25M3.6 3.6L4.45 4.45M11.55 11.55L12.4 12.4M3.6 12.4L4.45 11.55M11.55 4.45L12.4 3.6" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/>"#,
};

static MOON: Icon = Icon {
    name: "playground-moon",
    view: 16.0,
    body: r#"<path d="M13.25 9.5A5.5 5.5 0 0 1 6.5 2.75A5.5 5.5 0 1 0 13.25 9.5Z" stroke="currentColor" stroke-width="1.5" fill="none" stroke-linejoin="round"/>"#,
};

#[doc(hidden)] pub static MOTION: Icon = Icon {
    name: "playground-motion",
    view: 16.0,
    body: r#"<circle cx="10" cy="8" r="3.25" stroke="currentColor" stroke-width="1.5" fill="none"/><path d="M1.75 5.5H4.5M1.25 8H4M1.75 10.5H4.5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/>"#,
};
