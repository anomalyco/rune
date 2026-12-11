use std::sync::atomic::Ordering;

use rune::tok::{self, type_};
use rune::{
    Color, Cx, El, Image, Key, KeyEvent, ResizeEdge, SurfaceFit, Tx, col, el, row, spacer, text,
    text_input,
};

use super::{DESKTOP, Launcher, NOTES, Notes, UnsavedPrompt, matches, note_path, open_picked};

fn item_icon(icon: Option<&Image>, title: &str, on: bool, t: &tok::Theme) -> El {
    if let Some(img) = icon.filter(|i| i.size().is_some()) {
        return el().size(18.0, 18.0).pixels_fit(img.pixels(), SurfaceFit::Fit);
    }
    let initial = title.chars().next().unwrap_or('•').to_string();
    let bg = if on { Color::WHITE.alpha(0.22) } else { t.control_off.alpha(0.75) };
    let fg = if on { Color::WHITE } else { t.text_secondary };
    let box_el = el().size(18.0, 18.0).radius(4.0).fill(bg).center()
        .child(text(initial).font(type_::LABEL).color(fg));
    if icon.is_some_and(Image::is_not_found) { box_el } else { box_el.opacity(0.6) }
}

pub(super) fn notes_view(s: &Notes, _: &mut Cx<Notes>) -> El {
    let t = tok::theme(true);
    let accent = tok::accent(0, true);
    let entry = &NOTES[s.selected];
    let edited = s.edited[s.selected];
    let light = |c: (f32, f32, f32), dot: bool| {
        let base = el().size(12.0, 12.0).radius(6.0).center()
            .fill(if s.focused { Color { r: c.0, g: c.1, b: c.2, a: 1.0 } } else { t.control_off });
        if dot { base.child(el().size(4.0, 4.0).radius(2.0).fill(Color::BLACK.alpha(0.55))) } else { base }
    };
    let bar_title = if s.represented_attached { entry.file } else { "Notes" };
    let title_bar = row().h(38.0).px(14.0).gap(8.0).center_y()
        .child(light((1.0, 0.37, 0.34), edited)).child(light((1.0, 0.74, 0.18), false)).child(light((0.16, 0.79, 0.25), false))
        .child(spacer()).child(text(bar_title).font(type_::TITLE).color(t.text_secondary)).child(spacer())
        .child(el().w(52.0));
    let mut list = col().key("list").w(170.0).h_full().px(8.0).gap(2.0);
    for (i, entry) in NOTES.iter().enumerate() {
        let on = i == s.selected;
        let suffix = if s.edited[i] { " •" } else { "" };
        list = list.child(row().key(format!("note-{i}")).h(30.0).px(10.0).gap(8.0).radius(6.0).center_y()
            .fill(if on { accent.alpha(0.85) } else { Color::TRANSPARENT })
            .child(item_icon(s.icons.get(i), entry.title, on, &t))
            .child(text([entry.title, suffix].concat()).font(type_::BODY).color(if on { Color::WHITE } else { t.text }))
            .on_press(move |s: &mut Notes, tx: &mut Tx| s.select_note(i, tx)));
    }
    let chip = |key: &'static str, label: &'static str, active: bool| {
        row().key(key).role("button").label(label).focusable(true).h(26.0).px(10.0).radius(6.0).center_y()
            .fill(if active { accent.alpha(0.85) } else { t.control_off.alpha(0.75) })
            .child(text(label).font(type_::LABEL).color(if active { Color::WHITE } else { t.text }))
    };
    let toggle_edited = chip("toggle-edited", if edited { "Edited (mark saved)" } else { "Mark edited" }, edited)
        .on_press(|s: &mut Notes, tx: &mut Tx| {
            let next = !s.edited[s.selected];
            s.edited[s.selected] = next;
            tx.set_document_edited(next);
        });
    let toggle_file = chip(
        "toggle-file",
        if s.represented_attached { "Clear proxy file" } else { "Attach proxy file" },
        s.represented_attached,
    )
    .on_press(|s: &mut Notes, tx: &mut Tx| {
        s.represented_attached = !s.represented_attached;
        tx.set_represented_file(s.represented_attached.then(|| note_path(s.selected)));
    });
    let doc_status = if s.represented_attached {
        format!("{} · accepts_first_mouse: false", note_path(s.selected).display())
    } else {
        "No represented file · accepts_first_mouse: false".to_owned()
    };
    let page = col().key("page").grow(1.0).h_full().padding(20.0).gap(10.0).fill(t.bg)
        .child(text(entry.title).font(type_::TITLE.lh(22.0)).color(t.text))
        .child(text(entry.body).font(type_::BODY.lh(20.0)).color(t.text_secondary))
        .child(spacer())
        .child(row().gap(8.0).child(toggle_edited).child(toggle_file))
        .child(text(doc_status).font(type_::LABEL).color(t.text_secondary.alpha(0.75)))
        .child(text("⌘Space to search").font(type_::LABEL).color(t.text_secondary.alpha(0.7)));
    let mut root = col().w_full().h_full().fill(t.card)
        .child(if DESKTOP.load(Ordering::Relaxed) { title_bar } else { el().h(28.0) })
        .child(row().w_full().grow(1.0).child(list).child(page));
    if s.prompt != UnsavedPrompt::None {
        let is_quit = s.prompt == UnsavedPrompt::Quit;
        let unsaved = s.edited.iter().filter(|&&d| d).count();
        let verb = if is_quit { "quitting" } else { "closing" };
        let prompt_body = if unsaved == 1 {
            format!("1 note has unsaved changes. Save before {verb}?")
        } else {
            format!("{unsaved} notes have unsaved changes. Save before {verb}?")
        };
        let (discard_label, save_label) = if is_quit {
            ("Discard & Quit", "Save & Quit")
        } else {
            ("Discard & Close", "Save & Close")
        };
        let cancel = chip("close-cancel", "Cancel", false)
            .on_press(|s: &mut Notes| s.prompt = UnsavedPrompt::None);
        let discard = chip("close-discard", discard_label, false)
            .on_press(move |s: &mut Notes, tx: &mut Tx| {
                s.clear_unsaved(tx);
                if is_quit { tx.quit(); } else { tx.close_window(); }
            });
        let save = chip("close-save", save_label, true)
            .on_press(move |s: &mut Notes, tx: &mut Tx| {
                s.clear_unsaved(tx);
                if is_quit { tx.quit(); } else { tx.close_window(); }
            });
        let dialog = col()
            .key("close-confirm-dialog")
            .role("dialog")
            .label("Unsaved changes")
            .modal(true, |s: &mut Notes| s.prompt = UnsavedPrompt::None)
            .w(340.0)
            .padding(18.0)
            .gap(12.0)
            .radius(10.0)
            .fill(t.card)
            .border(1.0, Color::WHITE.alpha(0.14))
            .child(text("Unsaved changes").font(type_::TITLE).color(t.text))
            .child(text(prompt_body).font(type_::BODY).color(t.text_secondary))
            .child(row().gap(8.0).child(spacer()).child(cancel).child(discard).child(save));
        let scrim = el()
            .key("close-confirm-scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(Color::BLACK.alpha(0.45))
            .center()
            .child(dialog);
        root = root.child(scrim);
    }
    root
}

pub(super) fn launcher_view(s: &Launcher, _: &mut Cx<Launcher>) -> El {
    let t = tok::theme(true);
    let accent = tok::accent(0, true);
    let mut found = matches(&s.query.text).peekable();
    let field = text_input(&s.query, type_::BODY.lh(26.0)).key("query").label("Search notes").single_line().grow(1.0)
        .color(t.text).placeholder("Search notes", t.text_secondary)
        .on_edit(|s: &mut Launcher| &mut s.query)
        .on_input_key(|s: &mut Launcher, ev: &KeyEvent, tx: &mut Tx| {
            let n = matches(&s.query.text).count();
            match ev.key {
                Key::Down if n > 0 => s.picked = (s.picked + 1) % n,
                Key::Up if n > 0 => s.picked = (s.picked + n - 1) % n,
                Key::Escape => tx.close_window(),
                _ => return false,
            }
            true
        })
        .on_input_change(|s: &mut Launcher, _| s.picked = 0)
        .on_submit(open_picked);
    let mut panel = col().key("panel").w_full().grow(1.0).radius(14.0).clip_rounded(14.0)
        .fill(t.card).border(1.0, Color::WHITE.alpha(0.1))
        .child(row().h(56.0).px(18.0).gap(12.0).center_y().window_drag()
            .child(text("⌕").font(type_::TITLE.lh(26.0)).color(t.text_secondary))
            .child(field));
    if found.peek().is_some() {
        let mut results = col().key("results").padding(6.0).gap(2.0);
        for (row_i, i) in found.enumerate() {
            let on = row_i == s.picked;
            results = results.child(row().key(format!("result-{i}")).h(36.0).px(12.0).gap(10.0).radius(8.0).center_y()
                .fill(if on { accent.alpha(0.85) } else { Color::TRANSPARENT })
                .child(item_icon(s.icons.get(i), NOTES[i].title, on, &t))
                .child(text(NOTES[i].title).font(type_::BODY).color(if on { Color::WHITE } else { t.text })));
        }
        panel = panel.child(el().h(1.0).w_full().fill(t.separator)).child(results);
    }
    // 8-way interactive resize strips around the borderless launcher window.
    const EDGE: f32 = 6.0;
    const CORNER: f32 = 12.0;
    let corner_grip = el().key("resize-se").pin(None, None, Some(0.0), Some(0.0)).size(CORNER, CORNER)
        .window_resize(ResizeEdge::SouthEast)
        .child(el().pin(None, None, Some(4.0), Some(4.0)).size(5.0, 5.0).radius(2.5).fill(Color::WHITE.alpha(0.22)));
    col().w_full().h_full()
        .child(panel)
        .child(el().key("resize-n").pin(Some(CORNER), Some(0.0), Some(CORNER), None).h(EDGE).window_resize(ResizeEdge::North))
        .child(el().key("resize-s").pin(Some(CORNER), None, Some(CORNER), Some(0.0)).h(EDGE).window_resize(ResizeEdge::South))
        .child(el().key("resize-w").pin(Some(0.0), Some(CORNER), None, Some(CORNER)).w(EDGE).window_resize(ResizeEdge::West))
        .child(el().key("resize-e").pin(None, Some(CORNER), Some(0.0), Some(CORNER)).w(EDGE).window_resize(ResizeEdge::East))
        .child(el().key("resize-nw").pin(Some(0.0), Some(0.0), None, None).size(CORNER, CORNER).window_resize(ResizeEdge::NorthWest))
        .child(el().key("resize-ne").pin(None, Some(0.0), Some(0.0), None).size(CORNER, CORNER).window_resize(ResizeEdge::NorthEast))
        .child(el().key("resize-sw").pin(Some(0.0), None, None, Some(0.0)).size(CORNER, CORNER).window_resize(ResizeEdge::SouthWest))
        .child(corner_grip)
}

pub(super) fn menu_bar_view(_: &(), _: &mut Cx<()>) -> El {
    let ink = Color::WHITE.alpha(0.92);
    let item = |s: &'static str| text(s).font(type_::BODY).color(ink);
    row().w_full().h_full().px(14.0).gap(18.0).center_y().fill(Color::BLACK.alpha(0.22))
        .child(text("◆").font(type_::TITLE).color(ink))
        .child(text("Notes").font(type_::TITLE).color(ink))
        .child(item("File")).child(item("Edit")).child(item("View")).child(item("Window"))
        .child(spacer())
        .child(item("Sat 9:41"))
}
