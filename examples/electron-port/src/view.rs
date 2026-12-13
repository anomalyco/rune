//! Shared view for both the primary (`main`) and secondary (`secondary`) document windows.
//! Each window reads `cx.window_key()` to show its own active document while staying live-synced
//! over one `Workspace` state.

use rune::tok::{self, radius, space, type_};
use rune::{Color, Cx, El, PointerPress, ScrollSpec, Tx, col, el, row, spacer, text, text_input};

use crate::desktop::{
    open_files_dialog, open_row_context_menu, request_close_from_ui, save_file_dialog,
    trigger_background_notification,
};
use crate::state::{URL_SCHEME, UnsavedPrompt, WindowSlot, Workspace};

fn action_button(
    key: &'static str,
    label: &'static str,
    accent_fill: Option<Color>,
    t: tok::Theme,
    on_press: impl Fn(&mut Workspace, &mut Tx) + 'static,
) -> El {
    let bg = accent_fill.unwrap_or(t.control_off);
    let fg = if accent_fill.is_some() {
        Color::WHITE
    } else {
        t.text
    };
    row()
        .key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .h(28.0)
        .px(space::S3)
        .center()
        .radius(radius::SM)
        .fill(bg)
        .hover(t.hover)
        .press(t.press)
        .on_press(on_press)
        .child(text(label).font(type_::LABEL).color(fg).a11y_hidden())
}

pub(crate) fn view(s: &Workspace, cx: &mut Cx<Workspace>) -> El {
    let dark = cx.system_dark();
    let t = tok::theme(dark);
    let accent = tok::accent(0, dark);
    let slot = WindowSlot::from_key(cx.window_key());
    let active_idx = s.active_index(slot);
    let doc = &s.docs[active_idx];
    let unsaved = s.unsaved_count();

    let badge_text = if unsaved == 0 {
        "Badge: 0".to_owned()
    } else {
        format!("Badge: {unsaved} unsaved")
    };
    let badge_pill = row()
        .key("taskbar-badge")
        .role("status")
        .label(format!("Taskbar badge: {unsaved} unsaved"))
        .h(24.0)
        .px(space::S2)
        .center()
        .radius(radius::SM)
        .fill(if unsaved > 0 {
            accent.alpha(0.22)
        } else {
            t.control_track
        })
        .child(
            text(badge_text)
                .font(type_::LABEL)
                .color(if unsaved > 0 {
                    accent
                } else {
                    t.text_secondary
                })
                .a11y_hidden(),
        );

    let other_label = match slot {
        WindowSlot::Main => "Secondary Window",
        WindowSlot::Secondary => "Main Window",
    };

    let toolbar = row()
        .key("toolbar")
        .w_full()
        .h(46.0)
        .px(space::S3)
        .gap(space::S2)
        .center_y()
        .fill(t.card)
        .child(
            text(slot.label())
                .key("window-label")
                .font(type_::TITLE)
                .color(t.text),
        )
        .child(badge_pill)
        .child(
            row()
                .key("quiet-badge")
                .h(24.0)
                .px(space::S2)
                .center()
                .radius(radius::SM)
                .fill(t.control_track)
                .child(
                    text(if s.quiet_mode { "Quiet" } else { "Alerts on" })
                        .font(type_::LABEL)
                        .color(t.text_secondary),
                ),
        )
        .child(spacer())
        .child(action_button(
            "btn-new",
            "New",
            None,
            t,
            move |s: &mut Workspace, tx: &mut Tx| {
                s.new_doc(slot, tx);
            },
        ))
        .child(action_button(
            "btn-open",
            "Open",
            None,
            t,
            |_: &mut Workspace, tx: &mut Tx| {
                open_files_dialog(tx);
            },
        ))
        .child(action_button(
            "btn-save",
            "Save",
            doc.dirty.then_some(accent),
            t,
            move |s: &mut Workspace, tx: &mut Tx| s.save_active(slot, tx),
        ))
        .child(action_button(
            "btn-save-as",
            "Save As",
            None,
            t,
            |s: &mut Workspace, tx: &mut Tx| {
                save_file_dialog(s, tx);
            },
        ))
        .child(action_button(
            "btn-notify",
            "Notify",
            None,
            t,
            move |s: &mut Workspace, _: &mut Tx| {
                trigger_background_notification(s, slot);
            },
        ))
        .child(action_button(
            "btn-other-window",
            other_label,
            None,
            t,
            move |s: &mut Workspace, tx: &mut Tx| {
                s.focus_slot(slot.other(), None, tx);
            },
        ))
        .child(action_button(
            "btn-close",
            "Close",
            None,
            t,
            move |s: &mut Workspace, tx: &mut Tx| {
                request_close_from_ui(s, slot, tx);
            },
        ));

    let mut rows = col().key("doc-rows").w_full().gap(space::S1);
    let can_delete = s.docs.len() > 1;
    for (i, item) in s.docs.iter().enumerate() {
        let selected = i == active_idx;
        let in_main = i == s.main_doc;
        let in_sec = i == s.secondary_doc;
        let where_open = match (in_main, in_sec) {
            (true, true) => "Main + Secondary",
            (true, false) => "Main",
            (false, true) => "Secondary",
            (false, false) => "",
        };
        let suffix = if item.dirty { " •" } else { "" };
        let doc_id = item.id.clone();
        let is_dirty = item.dirty;
        let mut row_el = col()
            .key(format!("doc-row-{i}"))
            .role("listitem")
            .label([item.title.as_str(), suffix].concat())
            .focusable(true)
            .w_full()
            .px(space::S2)
            .py(space::S2)
            .gap(2.0)
            .radius(radius::SM)
            .fill(if selected {
                accent.alpha(0.85)
            } else {
                Color::TRANSPARENT
            })
            .hover(if selected {
                Color::TRANSPARENT
            } else {
                t.hover
            })
            .on_press(move |s: &mut Workspace, tx: &mut Tx| s.select_doc(slot, i, tx))
            .on_secondary_press(move |_: &mut Workspace, press: PointerPress, tx: &mut Tx| {
                open_row_context_menu(i, slot, press, is_dirty, can_delete, doc_id.clone(), tx);
            })
            .child(
                text([item.title.as_str(), suffix].concat())
                    .font(type_::BODY)
                    .color(if selected { Color::WHITE } else { t.text }),
            );
        if !where_open.is_empty() {
            row_el = row_el.child(text(where_open).font(type_::LABEL).color(if selected {
                Color::WHITE.alpha(0.8)
            } else {
                t.text_secondary
            }));
        }
        rows = rows.child(row_el);
    }

    let sidebar = col()
        .key("doc-list")
        .w(210.0)
        .h_full()
        .padding(space::S2)
        .gap(space::S2)
        .fill(t.card)
        .child(
            text("DOCUMENTS")
                .font(type_::SECTION)
                .color(t.text_secondary)
                .px(space::S2),
        )
        .child(
            col()
                .w_full()
                .grow(1.0)
                .scroll(ScrollSpec::default())
                .child(rows),
        )
        .child(
            text("Right-click a row for context menu")
                .font(type_::LABEL)
                .color(t.text_secondary)
                .px(space::S2),
        );

    let deep_link = format!("{URL_SCHEME}://open/{}", doc.id);
    let deep_link_copy = deep_link.clone();
    let link_chip = row()
        .key("deep-link-chip")
        .role("button")
        .label(format!("Copy {deep_link}"))
        .focusable(true)
        .h(24.0)
        .px(space::S2)
        .center()
        .radius(radius::SM)
        .fill(t.control_track)
        .hover(t.hover)
        .on_press(move |s: &mut Workspace, tx: &mut Tx| {
            tx.copy(deep_link_copy.clone());
            s.status = format!("Copied {deep_link_copy}");
        })
        .child(
            text(deep_link)
                .font(type_::MONO_CAPTION)
                .color(t.text_secondary)
                .a11y_hidden(),
        );

    let dirty_toggle = action_button(
        "toggle-dirty",
        if doc.dirty {
            "Unsaved (Mark Saved)"
        } else {
            "Mark Unsaved"
        },
        doc.dirty.then_some(accent),
        t,
        move |s: &mut Workspace, tx: &mut Tx| s.toggle_dirty(active_idx, slot, tx),
    );

    let editor = text_input(&doc.body, type_::BODY.lh(20.0))
        .key("doc-editor")
        .label("Document body")
        .placeholder("Type here to mark the document edited…", t.text_secondary)
        .return_inserts_newline(true)
        .color(t.text)
        .w_full()
        .grow(1.0)
        .padding(space::S3)
        .radius(radius::MD)
        .fill(t.card)
        .border(1.0, t.card_border)
        .on_edit(move |s: &mut Workspace| &mut s.active_doc_mut(slot).body)
        .on_input_change(move |s: &mut Workspace, tx: &mut Tx| s.mark_current_edited(slot, tx));

    let placement_note = if let Some(path) = &doc.path {
        format!("File: {}", path.display())
    } else if let Some(link) = &s.last_deep_link {
        format!("Last link: {link}")
    } else {
        match slot {
            WindowSlot::Main => s.main_placement,
            WindowSlot::Secondary => s.secondary_placement,
        }
        .map(|p| {
            format!(
                "Saved placement: {}×{} @ ({}, {})",
                p.content_size.0, p.content_size.1, p.position.0, p.position.1
            )
        })
        .unwrap_or_else(|| "Placement: default (move or resize to persist)".into())
    };

    let update_bar = update_status_bar(s, t, accent);

    let footer = row()
        .key("status-bar")
        .w_full()
        .h(30.0)
        .px(space::S3)
        .gap(space::S3)
        .center_y()
        .fill(t.card)
        .child(
            text(s.status.as_str())
                .key("status-text")
                .font(type_::LABEL)
                .color(t.text_secondary),
        )
        .child(spacer())
        .child(
            text(placement_note)
                .font(type_::LABEL)
                .color(t.text_secondary),
        );

    let editor_pane = col()
        .key("editor-pane")
        .grow(1.0)
        .h_full()
        .padding(space::S3)
        .gap(space::S2)
        .fill(t.bg)
        .child(
            row()
                .w_full()
                .gap(space::S2)
                .center_y()
                .child(
                    text(doc.title.as_str())
                        .key("doc-title")
                        .font(type_::TITLE.lh(22.0))
                        .color(t.text),
                )
                .child(link_chip)
                .child(spacer())
                .child(dirty_toggle),
        )
        .child(editor);

    let mut root = col()
        .key("workspace")
        .w_full()
        .h_full()
        .fill(t.bg)
        .child(toolbar)
        .child(el().w_full().h(1.0).fill(t.separator).a11y_hidden())
        .child(
            row()
                .w_full()
                .grow(1.0)
                .child(sidebar)
                .child(el().w(1.0).h_full().fill(t.separator).a11y_hidden())
                .child(editor_pane),
        )
        .child(el().w_full().h(1.0).fill(t.separator).a11y_hidden())
        .child(update_bar)
        .child(el().w_full().h(1.0).fill(t.separator).a11y_hidden())
        .child(footer);

    let show_prompt = match s.prompt {
        UnsavedPrompt::None => false,
        UnsavedPrompt::Close(target) => target == slot,
        UnsavedPrompt::Quit | UnsavedPrompt::UpdateRestart => slot == WindowSlot::Main,
    };
    if show_prompt {
        let is_update_restart = s.prompt == UnsavedPrompt::UpdateRestart;
        let is_quit = matches!(s.prompt, UnsavedPrompt::Quit | UnsavedPrompt::UpdateRestart);
        let heading = if is_update_restart {
            "Unsaved changes before update"
        } else {
            "Unsaved changes"
        };
        let body = if is_update_restart {
            let ver = s
                .updater
                .ready_version()
                .unwrap_or(crate::update_demo::DEMO_RELEASE_VERSION);
            format!(
                "Update v{ver} is ready to install, but {unsaved} unsaved document(s) have edits. Save before restarting?"
            )
        } else if is_quit {
            format!("{unsaved} unsaved document(s). Save before quitting?")
        } else {
            format!(
                "\"{}\" has unsaved changes. Save before closing?",
                doc.title
            )
        };
        let cancel = action_button(
            "prompt-cancel",
            "Cancel",
            None,
            t,
            |s: &mut Workspace, tx: &mut Tx| {
                s.cancel_prompt(tx);
            },
        );
        let discard = action_button(
            "prompt-discard",
            if is_quit {
                "Discard & Quit"
            } else {
                "Discard & Close"
            },
            None,
            t,
            move |s: &mut Workspace, tx: &mut Tx| {
                if is_quit {
                    s.discard_all(tx);
                    tx.quit();
                } else {
                    s.active_doc_mut(slot).dirty = false;
                    s.prompt = UnsavedPrompt::None;
                    s.sync_window_chrome(slot, tx);
                    tx.close_window();
                }
            },
        );
        let save = action_button(
            "prompt-save",
            if is_quit {
                "Save & Quit"
            } else {
                "Save & Close"
            },
            Some(accent),
            t,
            move |s: &mut Workspace, tx: &mut Tx| {
                if is_quit {
                    s.save_all(tx);
                    tx.quit();
                } else {
                    s.save_active(slot, tx);
                    s.prompt = UnsavedPrompt::None;
                    tx.close_window();
                }
            },
        );
        let dialog = col()
            .key("unsaved-dialog")
            .role("dialog")
            .label(heading)
            .modal(true, |s: &mut Workspace| {
                s.prompt = UnsavedPrompt::None;
                s.updater.on_quit_cancelled();
            })
            .w(400.0)
            .padding(space::S3)
            .gap(space::S3)
            .radius(radius::LG)
            .fill(t.card)
            .border(1.0, t.card_border)
            .child(text(heading).font(type_::TITLE).color(t.text))
            .child(
                text(body)
                    .font(type_::BODY.lh(20.0))
                    .color(t.text_secondary)
                    .w_full()
                    .wrap(),
            )
            .child(
                row()
                    .gap(space::S2)
                    .child(spacer())
                    .child(cancel)
                    .child(discard)
                    .child(save),
            );
        let scrim = el()
            .key("unsaved-scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(Color::BLACK.alpha(0.45))
            .center()
            .child(dialog);
        root = root.child(scrim);
    }

    root
}

fn update_status_bar(s: &Workspace, t: tok::Theme, accent: Color) -> El {
    use crate::update_demo::{CURRENT_VERSION, UpdateDemoState};

    let version_pill = row()
        .key("app-version")
        .h(22.0)
        .px(space::S2)
        .center()
        .radius(radius::SM)
        .fill(t.control_track)
        .child(
            text(format!("v{CURRENT_VERSION}"))
                .font(type_::MONO_CAPTION)
                .color(t.text_secondary),
        );

    let (summary, highlight, action) = match &s.updater.state {
        UpdateDemoState::Idle => (
            "rune-update · Loopback Ed25519 demo feed ready".to_owned(),
            false,
            action_button(
                "btn-update-check",
                "Check for Updates",
                None,
                t,
                |s: &mut Workspace, _: &mut Tx| s.check_for_updates(),
            ),
        ),
        UpdateDemoState::Checking => (
            "Checking local loopback feed for signed updates…".to_owned(),
            false,
            row()
                .key("btn-update-busy")
                .h(24.0)
                .px(space::S2)
                .center()
                .radius(radius::SM)
                .fill(t.control_track)
                .child(text("Checking…").font(type_::LABEL).color(t.text_secondary)),
        ),
        UpdateDemoState::Available { version, notes } => (
            format!("Update v{version} available · {notes}"),
            true,
            action_button(
                "btn-update-download",
                "Download",
                Some(accent),
                t,
                |s: &mut Workspace, _: &mut Tx| s.download_update(),
            ),
        ),
        UpdateDemoState::Downloading {
            version,
            downloaded,
            total,
            step,
        } => {
            let pct = ((*downloaded).min(*total) * 100)
                .checked_div(*total)
                .unwrap_or(0)
                .min(100);
            (
                format!("Downloading v{version} ({pct}% · {step})…"),
                true,
                row()
                    .key("btn-update-progress")
                    .h(24.0)
                    .px(space::S2)
                    .center()
                    .radius(radius::SM)
                    .fill(accent.alpha(0.2))
                    .child(
                        text(format!("{pct}%"))
                            .font(type_::MONO_CAPTION)
                            .color(accent),
                    ),
            )
        }
        UpdateDemoState::Ready { version, notes } => (
            format!("Update v{version} ready · {notes}"),
            true,
            action_button(
                "btn-update-restart",
                "Restart to Update",
                Some(accent),
                t,
                |s: &mut Workspace, tx: &mut Tx| s.request_update_restart(tx),
            ),
        ),
        UpdateDemoState::AwaitingQuit { version, .. } => (
            format!("Update v{version} ready · awaiting unsaved-changes consent"),
            true,
            action_button(
                "btn-update-restart",
                "Restart to Update",
                Some(accent),
                t,
                |s: &mut Workspace, tx: &mut Tx| s.request_update_restart(tx),
            ),
        ),
        UpdateDemoState::Installing { version } => (
            format!("Installing v{version} and relaunching…"),
            true,
            row()
                .key("btn-update-installing")
                .h(24.0)
                .px(space::S2)
                .center()
                .radius(radius::SM)
                .fill(accent.alpha(0.2))
                .child(text("Installing…").font(type_::LABEL).color(accent)),
        ),
        UpdateDemoState::Error(msg) => (
            format!("Update error: {msg}"),
            false,
            action_button(
                "btn-update-check",
                "Retry Check",
                None,
                t,
                |s: &mut Workspace, _: &mut Tx| s.check_for_updates(),
            ),
        ),
    };

    row()
        .key("update-bar")
        .w_full()
        .h(36.0)
        .px(space::S3)
        .gap(space::S2)
        .center_y()
        .fill(if highlight {
            accent.alpha(0.10)
        } else {
            t.card
        })
        .child(version_pill)
        .child(
            text(summary)
                .key("update-status")
                .font(type_::LABEL)
                .color(if highlight { t.text } else { t.text_secondary }),
        )
        .child(spacer())
        .child(action)
}
