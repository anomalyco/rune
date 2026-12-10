//! Side-by-side port of `examples/react-port/react/App.tsx` to idiomatic Rune.
//!
//! Run interactively: `cargo run -p react-port`
//! Render a scene:    `cargo run -p react-port -- --scene modal --snap target/react-port-modal.png`
//! Run headless test: `cargo test -p react-port`

#![forbid(unsafe_code)]

use std::time::Duration;

use rune::tok::{self, Theme, radius, type_};
use rune::{
    App, AppSpec, Color, Cursor, Cx, El, Key, KeyEvent, Latest, LineCap, LiveRegion, ScrollSpec,
    Shape, TextEdit, Tx, canvas, col, el, hairline, memo, row, spacer, text, text_input,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub id: u64,
    pub title: String,
    pub sender: String,
    pub body: String,
    pub unread: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadState {
    Loading,
    Ready(Vec<Item>),
    Error(String),
}

// was: multiple `useState` hooks + `useRef`s scattered across `App()`.
// In Rune, every piece of UI state lives in one owned struct `State`.
pub struct State {
    pub load: LoadState,
    pub filter: TextEdit,
    pub selected: Option<u64>,
    pub next_id: u64,
    pub modal_open: bool,
    pub draft_title: TextEdit,
    pub draft_body: TextEdit,
    pub form_error: Option<String>,
    // was: `useEffect` fetch + `let cancelled = false` cleanup flag.
    // `Latest<T>` runs work off the UI thread and drops stale replies automatically.
    pub loader: Latest<Result<Vec<Item>, String>>,
    pub load_delay: Duration,
    pub fail_next_load: bool,
}

impl Default for State {
    fn default() -> Self {
        Self::with_delay(Duration::from_millis(80))
    }
}

pub fn seed_items() -> Vec<Item> {
    vec![
        Item {
            id: 1,
            title: "Design review notes".into(),
            sender: "Maya Lin".into(),
            body: "Updated the spacing tokens and confirmed the narrow-viewport flex rules.".into(),
            unread: true,
        },
        Item {
            id: 2,
            title: "Release checklist".into(),
            sender: "Devon Brooks".into(),
            body: "All headless tree snapshots are green; ready to cut the build.".into(),
            unread: true,
        },
        Item {
            id: 3,
            title: "Accessibility audit".into(),
            sender: "Priya Nair".into(),
            body: "Verified modal focus return, Escape dismissal, and live-region alerts.".into(),
            unread: false,
        },
        Item {
            id: 4,
            title: "Q4 roadmap sync".into(),
            sender: "Sam Rivera".into(),
            body: "Porting the inbox surface first, then moving on to settings and search.".into(),
            unread: false,
        },
    ]
}

impl State {
    pub fn with_delay(load_delay: Duration) -> Self {
        Self {
            load: LoadState::Loading,
            filter: TextEdit::default(),
            selected: None,
            next_id: 5,
            modal_open: false,
            draft_title: TextEdit::default(),
            draft_body: TextEdit::default(),
            form_error: None,
            loader: Latest::default(),
            load_delay,
            fail_next_load: false,
        }
    }

    // was: `useEffect(() => { ... fetch ... }, [reloadNonce])`.
    pub fn begin_load(&mut self) {
        self.load = LoadState::Loading;
        self.selected = None;
        let delay = self.load_delay;
        let fail = self.fail_next_load;
        self.fail_next_load = false;
        self.loader.request((delay, fail), |(delay, fail)| {
            if !delay.is_zero() {
                std::thread::sleep(delay);
            }
            if fail {
                Err("Could not reach inbox service. Check your connection and retry.".into())
            } else {
                Ok(seed_items())
            }
        });
    }

    // was: `useMemo(() => filterItems(load, query), [load, query])`.
    pub fn visible_items(&self) -> Vec<&Item> {
        let LoadState::Ready(items) = &self.load else {
            return Vec::new();
        };
        let needle = self.filter.text.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return items.iter().collect();
        }
        items
            .iter()
            .filter(|item| {
                item.title.to_ascii_lowercase().contains(&needle)
                    || item.sender.to_ascii_lowercase().contains(&needle)
                    || item.body.to_ascii_lowercase().contains(&needle)
            })
            .collect()
    }

    pub fn selected_item(&self) -> Option<&Item> {
        let visible = self.visible_items();
        self.selected
            .and_then(|id| visible.iter().copied().find(|item| item.id == id))
            .or_else(|| visible.first().copied())
    }

    fn select(&mut self, id: u64, tx: &mut Tx) {
        self.selected = Some(id);
        if let LoadState::Ready(items) = &mut self.load
            && let Some(item) = items.iter_mut().find(|item| item.id == id)
        {
            item.unread = false;
        }
        tx.scroll_into_view(format!("item-{id}"));
    }

    fn toggle_unread(&mut self, id: u64) {
        if let LoadState::Ready(items) = &mut self.load
            && let Some(item) = items.iter_mut().find(|item| item.id == id)
        {
            item.unread = !item.unread;
        }
    }

    // was: `deleteSelected` + `requestAnimationFrame(() => rowRefs.current.get(nextId)?.focus())`.
    // In Rune, `Tx::focus` targets the keyed element directly on the same commit.
    fn delete_selected(&mut self, tx: &mut Tx) {
        let Some(current_id) = self.selected_item().map(|item| item.id) else {
            return;
        };
        let visible_ids: Vec<u64> = self.visible_items().iter().map(|item| item.id).collect();
        let pos = visible_ids.iter().position(|&id| id == current_id).unwrap_or(0);
        let next_visible: Vec<u64> = visible_ids.into_iter().filter(|&id| id != current_id).collect();
        let next_id = next_visible
            .get(pos)
            .copied()
            .or_else(|| pos.checked_sub(1).and_then(|prev| next_visible.get(prev).copied()));

        let mut deleted_title = String::new();
        if let LoadState::Ready(items) = &mut self.load {
            if let Some(item) = items.iter().find(|item| item.id == current_id) {
                deleted_title = item.title.clone();
            }
            items.retain(|item| item.id != current_id);
        }

        self.selected = next_id;
        tx.announce(format!("Deleted {deleted_title}"), LiveRegion::Polite);
        if let Some(id) = next_id {
            tx.focus(format!("item-{id}"), true);
        } else {
            tx.focus("filter", false);
        }
    }

    fn open_modal(&mut self) {
        self.draft_title.replace_text("");
        self.draft_body.replace_text("");
        self.form_error = None;
        self.modal_open = true;
    }

    // was: `closeModal` + `newBtnRef.current?.focus()`.
    fn close_modal(&mut self, tx: &mut Tx) {
        self.modal_open = false;
        self.form_error = None;
        tx.focus("new-item", true);
    }

    fn submit_modal(&mut self, tx: &mut Tx) {
        let title = self.draft_title.text.trim().to_owned();
        if title.is_empty() {
            let msg = "Title is required";
            self.form_error = Some(msg.into());
            tx.announce(msg, LiveRegion::Assertive);
            tx.focus("draft-title", true);
            return;
        }
        let body = self.draft_body.text.trim().to_owned();
        let id = self.next_id;
        self.next_id += 1;
        let created = Item {
            id,
            title: title.clone(),
            sender: "You".into(),
            body: if body.is_empty() {
                "No description provided.".into()
            } else {
                body
            },
            unread: true,
        };
        match &mut self.load {
            LoadState::Ready(items) => items.insert(0, created),
            load => *load = LoadState::Ready(vec![created]),
        }
        self.selected = Some(id);
        self.modal_open = false;
        self.form_error = None;
        tx.announce(format!("Added {title}"), LiveRegion::Polite);
        tx.focus(format!("item-{id}"), true);
    }
}

// was: `useEffect` completion writing into `setLoad`.
// Runs at frame start; returns `false` at rest so idle windows draw nothing.
pub fn poll(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    let Some(result) = s.loader.take() else {
        return false;
    };
    match result {
        Ok(items) => {
            s.selected = items.first().map(|item| item.id);
            s.load = LoadState::Ready(items);
        }
        Err(message) => {
            s.selected = None;
            s.load = LoadState::Error(message);
        }
    }
    tx.instant();
    true
}

// Vector reload icon instead of a Unicode glyph (`↻`), which renders as a box on web builds
// without system font fallback (see `REACT.md` and `WEB.md`).
fn reload_icon(color: Color) -> El {
    let shape = Shape::new()
        .view_box(16.0, 16.0)
        .stroke_svg("M13 8a5 5 0 1 1-1.46-3.54M13 3v2.5h-2.5", 1.5, LineCap::Round, color);
    canvas(shape).size(16.0, 16.0)
}

// was: `const InboxRow = React.memo(...)`.
// Every visual and semantic dependency is hashed into `memo`'s version tuple, and `on_press`
// captures the stable `item.id` (never a `Vec` index, because reused memos keep their closures).
fn inbox_row(item: &Item, selected: bool, dark: bool) -> El {
    let id = item.id;
    let title = item.title.clone();
    let sender = item.sender.clone();
    let unread = item.unread;
    memo(
        format!("row-{id}"),
        (id, item.title.as_str(), item.sender.as_str(), unread, selected, dark),
        || {
            let t = tok::theme(dark);
            let accent = tok::accent(0, dark);
            let bg = if selected { accent.alpha(0.18) } else { Color::TRANSPARENT };
            let border = if selected { accent.alpha(0.55) } else { Color::TRANSPARENT };
            let dot = if unread {
                el().size(7.0, 7.0).radius(3.5).fill(accent)
            } else {
                el().size(7.0, 7.0)
            };
            row()
                .key(format!("item-{id}"))
                .role("option")
                .focusable(true)
                .focus_selected(selected)
                .focus_fill(accent.alpha(0.12))
                .cursor(Cursor::Pointer)
                .w_full()
                .px(10.0)
                .py(9.0)
                .gap(8.0)
                .center_y()
                .radius(radius::SM)
                .fill(bg)
                .border(1.0, border)
                .hover_fill(t.hover)
                .press_fill(t.press)
                .on_press(move |s: &mut State, tx: &mut Tx| s.select(id, tx))
                .child(dot)
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .gap(2.0)
                        .child(
                            text(title)
                                .font(if unread { type_::TITLE } else { type_::BODY })
                                .color(t.text)
                                .truncate(),
                        )
                        .child(text(sender).font(type_::LABEL).color(t.text_secondary).truncate()),
                )
        },
    )
}

fn action_button(key: &'static str, label: &'static str, primary: bool, t: Theme, dark: bool) -> El {
    let accent = tok::accent(0, dark);
    let fill = if primary { accent } else { t.control_off };
    let ink = if primary { Color::WHITE } else { t.text };
    el().key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .focus_on_press()
        // Focused buttons press on Space by default (AppKit); add `.press_on_return()` for web parity.
        .press_on_return()
        .cursor(Cursor::Pointer)
        .h(32.0)
        .px(12.0)
        .center()
        .radius(radius::SM)
        .fill(fill)
        .hover_fill(if primary { accent.brightness(1.08) } else { t.hover })
        .press_fill(if primary { accent.brightness(0.92) } else { t.press })
        .child(text(label).font(type_::LABEL).color(ink))
}

fn sidebar(s: &State, t: Theme, dark: bool) -> El {
    let accent = tok::accent(0, dark);
    let visible = s.visible_items();
    let selected_id = s.selected_item().map(|item| item.id);

    // was: `<button aria-label="Reload inbox" title="Reload inbox">`
    let reload_btn = el()
        .key("reload")
        .role("button")
        .label("Reload inbox")
        .help("Reload inbox")
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .size(32.0, 32.0)
        .center()
        .radius(radius::SM)
        .fill(t.control_off)
        .hover_fill(t.hover)
        .press_fill(t.press)
        .on_press(|s: &mut State, tx: &mut Tx| {
            tx.instant();
            s.begin_load();
        })
        .child(reload_icon(t.text));

    let new_btn = action_button("new-item", "New item", true, t, dark)
        .on_press(|s: &mut State| s.open_modal());

    let header = row()
        .w_full()
        .center_y()
        .justify_between()
        .gap(8.0)
        .child(text("Inbox").role("heading").level(1).font(type_::TITLE).color(t.text))
        .child(row().gap(6.0).child(reload_btn).child(new_btn));

    // was: controlled `<input value={query} onChange={e => setQuery(e.target.value)} />`
    let mut filter_row = row().w_full().gap(6.0).center_y().child(
        text_input(&s.filter, type_::BODY)
            .key("filter")
            .label("Filter items")
            .placeholder("Filter items...", t.text_secondary)
            .color(t.text)
            .grow(1.0)
            .shrink()
            .h(34.0)
            .px(10.0)
            .radius(radius::SM)
            .fill(t.card)
            .border(1.0, t.card_border)
            .focus_border(accent)
            .on_edit(|s: &mut State| &mut s.filter),
    );
    if !s.filter.text.is_empty() {
        filter_row = filter_row.child(
            action_button("clear-filter", "Clear", false, t, dark)
                .on_press(|s: &mut State| s.filter.replace_text("")),
        );
    }

    let body = match &s.load {
        LoadState::Loading => col()
            .key("loading")
            .role("status")
            .w_full()
            .grow(1.0)
            .center()
            .child(text("Loading inbox...").font(type_::BODY).color(t.text_secondary)),
        LoadState::Error(message) => col()
            .key("load-error")
            .role("alert")
            .w_full()
            .grow(1.0)
            .center()
            .gap(12.0)
            .padding(12.0)
            .child(text(message.clone()).font(type_::BODY).color(t.text).wrap())
            .child(
                action_button("retry-load", "Retry", true, t, dark).on_press(|s: &mut State| {
                    s.begin_load();
                }),
            ),
        LoadState::Ready(_) if visible.is_empty() => col()
            .key("empty")
            .w_full()
            .grow(1.0)
            .center()
            .child(text("No matching items.").font(type_::BODY).color(t.text_secondary)),
        LoadState::Ready(_) => {
            // was: `<div role="listbox" onKeyDown={handleListKeyDown}>`.
            // `.focus_group().focus_follows()` handles Up/Down/Home/End navigation and selection.
            let mut list = col()
                .key("inbox-list")
                .role("listbox")
                .label("Inbox items")
                .focus_group()
                .focus_follows()
                .w_full()
                .gap(4.0)
                .on_key(|s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
                    if matches!(ev.key, Key::Delete | Key::Backspace) && !ev.mods.cmd {
                        s.delete_selected(tx);
                        true
                    } else {
                        false
                    }
                });
            for item in visible {
                let is_selected = selected_id == Some(item.id);
                list = list.child(inbox_row(item, is_selected, dark));
            }
            // Note `.min_h(0.0)` so the grown scroll viewport never collapses inside a flex column.
            col()
                .key("list-viewport")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list)
        }
    };

    col()
        .key("sidebar")
        .role("region")
        .label("Inbox list")
        .w(320.0)
        .h_full()
        .min_h(0.0)
        .padding(16.0)
        .gap(12.0)
        .fill(t.bg)
        .child(header)
        .child(filter_row)
        .child(body)
}

fn detail_pane(s: &State, t: Theme, dark: bool) -> El {
    let content = match s.selected_item() {
        Some(item) => {
            let id = item.id;
            let read_label = if item.unread { "Mark read" } else { "Mark unread" };
            col()
                .key("detail-card")
                .w_full()
                .max_w(540.0)
                .gap(12.0)
                .padding(20.0)
                .radius(radius::LG)
                .fill(t.card)
                .border(1.0, t.card_border)
                .child(
                    row()
                        .w_full()
                        .center_y()
                        .justify_between()
                        .gap(12.0)
                        .child(
                            text(item.title.clone())
                                .key("detail-title")
                                .role("heading")
                                .level(2)
                                .font(type_::TITLE)
                                .color(t.text)
                                .shrink()
                                .wrap(),
                        )
                        .child(
                            row()
                                .gap(6.0)
                                .child(
                                    action_button("toggle-unread", read_label, false, t, dark)
                                        .on_press(move |s: &mut State| s.toggle_unread(id)),
                                )
                                .child(
                                    action_button("delete-item", "Delete", false, t, dark)
                                        .on_press(|s: &mut State, tx: &mut Tx| s.delete_selected(tx)),
                                ),
                        ),
                )
                .child(
                    text(format!("From {}", item.sender))
                        .font(type_::LABEL)
                        .color(t.text_secondary),
                )
                .child(hairline(t.separator).w_full())
                .child(text(item.body.clone()).font(type_::BODY).color(t.text).w_full().wrap())
        }
        None => col()
            .key("detail-empty")
            .w_full()
            .h_full()
            .center()
            .child(text("Select an item to read it.").font(type_::BODY).color(t.text_secondary)),
    };

    col()
        .key("detail")
        .role("main")
        .label("Item details")
        .grow(1.0)
        .shrink()
        .h_full()
        .min_h(0.0)
        .padding(24.0)
        .fill(t.bg)
        .child(content)
}

// was: React portal + backdrop + manual Escape listener + `newBtnRef.current?.focus()`.
fn new_item_modal(s: &State, t: Theme, dark: bool) -> El {
    let accent = tok::accent(0, dark);
    let danger = Color { r: 0.90, g: 0.28, b: 0.26, a: 1.0 };
    let has_error = s.form_error.is_some();

    let mut title_field = text_input(&s.draft_title, type_::BODY)
        .key("draft-title")
        .label("Title")
        .placeholder("Item title", t.text_secondary)
        .color(t.text)
        .required(true)
        .invalid(has_error)
        .autofocus()
        .w_full()
        .h(36.0)
        .px(10.0)
        .radius(radius::SM)
        .fill(t.bg)
        .border(1.0, if has_error { danger } else { t.card_border })
        .focus_border(if has_error { danger } else { accent })
        .on_edit(|s: &mut State| &mut s.draft_title)
        .on_input_change(|s: &mut State, _| {
            if s.form_error.is_some() && !s.draft_title.text.trim().is_empty() {
                s.form_error = None;
            }
        })
        .on_submit(|s: &mut State, tx: &mut Tx| s.submit_modal(tx));
    if has_error {
        title_field = title_field.described_by("draft-title-error");
    }

    let body_field = text_input(&s.draft_body, type_::BODY)
        .key("draft-body")
        .label("Notes")
        .placeholder("Notes (optional)", t.text_secondary)
        .color(t.text)
        .w_full()
        .h(36.0)
        .px(10.0)
        .radius(radius::SM)
        .fill(t.bg)
        .border(1.0, t.card_border)
        .focus_border(accent)
        .on_edit(|s: &mut State| &mut s.draft_body)
        .on_submit(|s: &mut State, tx: &mut Tx| s.submit_modal(tx));

    let mut dialog = col()
        .key("new-item-dialog")
        .role("dialog")
        .labelled_by("modal-title")
        .w(420.0)
        .padding(20.0)
        .gap(12.0)
        .radius(radius::LG)
        .fill(t.card)
        .border(1.0, t.card_border)
        .shadow(12.0, 28.0, t.shadow)
        .modal_tx(true, State::close_modal)
        .on_escape(State::close_modal)
        .focus_return("new-item")
        .child(
            text("New item")
                .key("modal-title")
                .role("heading")
                .level(2)
                .font(type_::TITLE)
                .color(t.text),
        )
        .child(title_field);

    if let Some(err) = &s.form_error {
        dialog = dialog.child(
            text(err.clone())
                .key("draft-title-error")
                .role("alert")
                .font(type_::LABEL)
                .color(danger),
        );
    }

    dialog = dialog.child(body_field).child(
        row()
            .w_full()
            .gap(8.0)
            .justify_end()
            .child(spacer())
            .child(
                action_button("modal-cancel", "Cancel", false, t, dark)
                    .on_press(|s: &mut State, tx: &mut Tx| s.close_modal(tx)),
            )
            .child(
                action_button("modal-submit", "Create", true, t, dark)
                    .default_button()
                    .on_press(|s: &mut State, tx: &mut Tx| s.submit_modal(tx)),
            ),
    );

    el().key("modal-backdrop")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .fill(Color { r: 0.0, g: 0.0, b: 0.0, a: 0.48 })
        .child(dialog)
}

// was: `export default function App()` returning JSX.
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let dark = cx.system_dark();
    let t = tok::theme(dark);

    let mut root = el()
        .key("root")
        .w_full()
        .h_full()
        .fill(t.bg)
        .child(
            row()
                .key("shell")
                .w_full()
                .h_full()
                .min_h(0.0)
                .child(sidebar(s, t, dark))
                .child(el().w(1.0).h_full().fill(t.separator))
                .child(detail_pane(s, t, dark)),
        );

    if s.modal_open {
        root = root.child(new_item_modal(s, t, dark));
    }
    root
}

// was: Storybook stories (`--scene loading|loaded|error|modal --snap ...`).
fn scene_loading(s: &mut State) {
    s.loader.cancel();
    s.load = LoadState::Loading;
    s.selected = None;
    s.modal_open = false;
}

fn scene_loaded(s: &mut State) {
    s.loader.cancel();
    let items = seed_items();
    s.selected = items.first().map(|item| item.id);
    s.load = LoadState::Ready(items);
    s.modal_open = false;
}

fn scene_error(s: &mut State) {
    s.loader.cancel();
    s.load = LoadState::Error("Could not reach inbox service. Check your connection and retry.".into());
    s.selected = None;
    s.modal_open = false;
}

fn scene_modal(s: &mut State) {
    scene_loaded(s);
    s.open_modal();
}

pub fn spec() -> AppSpec<State> {
    AppSpec {
        scenes: &[
            ("loading", scene_loading),
            ("loaded", scene_loaded),
            ("error", scene_error),
            ("modal", scene_modal),
        ],
        setup: Some(|s: &mut State, waker| s.loader.set_waker(waker)),
        poll: Some(poll),
        ..AppSpec::new("Inbox — React Port", (920.0, 620.0), State::default, view)
    }
}

pub fn app_with_delay(delay: Duration) -> App<State> {
    let app = App::new(spec()).strict_keys(true);
    let handle = app.handle();
    app.init(move || State::with_delay(delay))
        .on_ready(move |_| {
            handle.update(|s, tx| {
                tx.instant();
                s.begin_load();
            });
        })
}

pub fn start() {
    app_with_delay(Duration::from_millis(80)).run();
}