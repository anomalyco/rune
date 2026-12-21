//! Tests that rune-kit's default accessible names and `TabWords` resolve through
//! `rune::set_labels`, while names set explicitly on a component still win.

use std::borrow::Cow;
use std::sync::{Mutex, MutexGuard};

use rune::{Cx, El, Env, Label, Runtime, TextEdit, col, el};
use rune_kit::shell::{RowStatus, TabItem, TabItemStatus, TabOrientation, TabWords};
use rune_kit::{
    Cell, CodeEditor, CodeView, Combobox, ComboboxEvent, ComboboxOption, ComboboxState, Dialog,
    FindBar, FoldLabel, FoldRange, ImageZoom, Kit, LineNumberGutter, Loader, Popover, Preview,
    SidebarRow, Spinner, Stage, StageZoom, TabStrip, Table, TableColumn, TableState, TextField,
    TextInput, Toast, root,
};

struct LabelsReset(#[allow(dead_code)] MutexGuard<'static, ()>);

impl Drop for LabelsReset {
    fn drop(&mut self) {
        rune::set_labels(|_| None);
    }
}

fn lock_labels() -> LabelsReset {
    static LOCK: Mutex<()> = Mutex::new(());
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    rune::set_labels(|_| None);
    LabelsReset(guard)
}

fn install_german_labels() {
    rune::set_labels(|l| match l {
        Label::Close => Some("Schließen".into()),
        Label::Copy => Some("Kopieren".into()),
        Label::Clear => Some("Leeren".into()),
        Label::CloseTab => Some("Tab schließen".into()),
        Label::Working => Some("Arbeitet".into()),
        Label::NeedsAttention => Some("Aufmerksamkeit".into()),
        Label::Unread => Some("Ungelesen".into()),
        Label::Failed => Some("Fehlgeschlagen".into()),
        Label::Saved => Some("Gespeichert".into()),
        Label::Loading => Some("Wird geladen".into()),
        Label::Search(None) => Some("Suchen".into()),
        Label::Search(Some(name)) => Some(format!("{name} durchsuchen")),
        Label::ZoomIn => Some("Vergrößern".into()),
        Label::ZoomOut => Some("Verkleinern".into()),
        Label::ZoomToFit => Some("Anpassen".into()),
        Label::ContextMenu => Some("Kontextmenü".into()),
        Label::PreviousMatch => Some("Vorheriger Treffer".into()),
        Label::NextMatch => Some("Nächster Treffer".into()),
        Label::NoMatches => Some("Keine Treffer".into()),
        Label::MatchCount(cur, total) => Some(format!("{cur} von {total}")),
        Label::ExpandFold(line) => Some(format!("Zeile {line} ausklappen")),
        Label::CollapseFold(line) => Some(format!("Zeile {line} einklappen")),
        _ => None,
    });
}

#[test]
fn kit_accessible_names_and_tab_words_follow_set_labels_and_respect_overrides() {
    let _lock = lock_labels();
    install_german_labels();

    struct S {
        edit_clear: TextEdit,
        edit_copy: TextEdit,
        field_copy: TextEdit,
        combo_default: ComboboxState,
        combo_custom: ComboboxState,
        zoom_default: ImageZoom,
        zoom_custom: ImageZoom,
        stage: StageZoom,
    }

    impl Default for S {
        fn default() -> Self {
            let mut combo_default = ComboboxState::default();
            combo_default.step(ComboboxEvent::Toggle { current: None });
            let mut combo_custom = ComboboxState::default();
            combo_custom.step(ComboboxEvent::Toggle { current: None });
            Self {
                edit_clear: TextEdit::new("hello"),
                edit_copy: TextEdit::new("secret"),
                field_copy: TextEdit::new("token"),
                combo_default,
                combo_custom,
                zoom_default: ImageZoom::new(),
                zoom_custom: ImageZoom::new(),
                stage: StageZoom::default(),
            }
        }
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let options = [ComboboxOption::new("m1", "Model 1")];

        // Dialog default vs explicit close_label.
        Dialog::new("dlg-default", "Titel")
            .open(true)
            .on_close(|_: &mut S| {})
            .build(&k, &mut layer);
        Dialog::new("dlg-custom", "Titel")
            .open(true)
            .close_label("Abbrechen")
            .on_close(|_: &mut S| {})
            .build(&k, &mut layer);

        // Popover with title (mounts close button).
        let pop = Popover::new("pop")
            .trigger(el().key("pop-t").size(20.0, 20.0))
            .title("Details")
            .open(true)
            .build(&k, &mut layer);

        // Combobox default vs explicit search_label / search_placeholder.
        let cb_def = Combobox::new("cb-def", &s.combo_default, &options, |s: &mut S| &mut s.combo_default)
            .label("Modelle")
            .build(&k, &mut layer);
        let cb_cus = Combobox::new("cb-cus", &s.combo_custom, &options, |s: &mut S| &mut s.combo_custom)
            .label("Modelle")
            .search_placeholder("Filter…")
            .search_label("Eigene Suche")
            .build(&k, &mut layer);

        // Toast with close button.
        let toast = Toast::new("t1", "Gespeichert").closable().build(&k);

        // Sidebar rows with statuses and close button.
        let sb_busy = SidebarRow::new("Build").status(RowStatus::Busy).on_close(|_: &mut S, _| {}).build(&k).key("sb-busy");
        let sb_attn = SidebarRow::new("Review").status(RowStatus::Attention).build(&k).key("sb-attn");
        let sb_unread = SidebarRow::new("Chat").status(RowStatus::Unread).build(&k).key("sb-unread");

        // TextInput clear & copy, TextField copy.
        let ti_clear = TextInput::new(&s.edit_clear).clear_button().build(&k).key("ti-clear");
        let ti_clear_cus = TextInput::new(&s.edit_clear).clear_button().clear_button_label("Filter leeren").build(&k).key("ti-clear-cus");
        let ti_copy = TextInput::new(&s.edit_copy).copy_button().build(&k).key("ti-copy");
        let tf_copy = TextField::new("API Key", &s.field_copy).copyable().build(&k).key("tf-copy");

        // Spinner & Loader.
        let spin = Spinner::new().build(&k).key("spin");
        let load = Loader::new().build(&k).key("load");

        // TabStrip default TabWords vs explicit partial override.
        let tabs_def = TabStrip::new("tabs-def", TabOrientation::Horizontal).tabs(vec![
            TabItem::new("a", "One").status(Some(TabItemStatus::Busy)),
            TabItem::new("b", "Two").status(Some(TabItemStatus::Attention)),
            TabItem::new("c", "Three").status(Some(TabItemStatus::Unread)),
            TabItem::new("d", "Four").status(Some(TabItemStatus::Failed)),
            TabItem::new("e", "Five").status(Some(TabItemStatus::Saved)),
        ]).on_close(|_: &mut S, _, _| {}).build(&k);
        let tabs_cus = TabStrip::new("tabs-cus", TabOrientation::Horizontal).tabs(vec![
            TabItem::new("x", "Custom").status(Some(TabItemStatus::Busy)),
            TabItem::new("y", "Custom Saved").status(Some(TabItemStatus::Saved)),
        ]).words(TabWords { close: "Tab zu", busy: "Läuft", saved: "Gesichert", ..TabWords::default() })
            .on_close(|_: &mut S, _, _| {}).build(&k);

        // ImageZoom default vs custom labels + Stage default labels.
        let iz_def = Preview::new(|s: &mut S| &mut s.zoom_default, [100.0, 100.0], el().size(100.0, 100.0))
            .build(&s.zoom_default, &k, [400.0, 300.0], true).key("iz-def");
        let iz_cus = Preview::new(|s: &mut S| &mut s.zoom_custom, [100.0, 100.0], el().size(100.0, 100.0))
            .labels("Kleiner", "Passen", "Größer", "Weg")
            .build(&s.zoom_custom, &k, [400.0, 300.0], true).key("iz-cus");
        let stage = Stage::new(|s: &mut S| &mut s.stage, [100.0, 100.0], el().size(100.0, 100.0))
            .build(&s.stage, &k, [300.0, 200.0]).key("stage");

        let body = col().w_full().h_full().gap(4.0)
            .child(pop).child(cb_def).child(cb_cus).child(toast)
            .child(sb_busy).child(sb_attn).child(sb_unread)
            .child(ti_clear).child(ti_clear_cus).child(ti_copy).child(tf_copy)
            .child(spin).child(load)
            .child(tabs_def).child(tabs_cus)
            .child(iz_def).child(iz_cus).child(stage);
        root(body, layer)
    }

    let mut rt = Runtime::new(S::default(), view, (800.0, 900.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let by_path = |needle: &str| els.iter().find(|e| e.path.contains(needle)).unwrap_or_else(|| panic!("missing element containing {needle:?}"));

    // Dialog close buttons.
    assert_eq!(by_path("dlg-default-dialog/header/close").label.as_deref(), Some("Schließen"));
    assert_eq!(by_path("dlg-custom-dialog/header/close").label.as_deref(), Some("Abbrechen"));

    // Popover close button.
    assert_eq!(by_path("pop-content/header/close").label.as_deref(), Some("Schließen"));

    // Toast close button.
    assert_eq!(by_path("t1/top/close").label.as_deref(), Some("Schließen"));

    // Sidebar statuses & close button.
    assert_eq!(by_path("sb-busy/status/close").label.as_deref(), Some("Schließen"));
    assert_eq!(by_path("sb-busy").description.as_deref(), Some("Arbeitet"));
    assert_eq!(by_path("sb-attn").description.as_deref(), Some("Aufmerksamkeit"));
    assert_eq!(by_path("sb-unread").description.as_deref(), Some("Ungelesen"));

    // TextInput clear/copy & TextField copy.
    assert_eq!(by_path("ti-clear/action").label.as_deref(), Some("Leeren"));
    assert_eq!(by_path("ti-clear/action").help, None);
    assert_eq!(by_path("ti-clear-cus/action").label.as_deref(), Some("Filter leeren"));
    assert_eq!(by_path("ti-clear-cus/action").help.as_deref(), Some("Filter leeren"));
    assert_eq!(by_path("ti-copy/action").label.as_deref(), Some("Kopieren"));
    assert_eq!(by_path("tf-copy/wrapper/copy").label.as_deref(), Some("Kopieren"));

    // Spinner & Loader.
    assert_eq!(by_path("spin").label.as_deref(), Some("Wird geladen"));
    assert_eq!(by_path("load").label.as_deref(), Some("Wird geladen"));

    // Combobox search field (default vs custom).
    let cb_def_field = els.iter().find(|e| e.path.contains("cb-def-content") && e.label.as_deref() == Some("Modelle durchsuchen"));
    assert!(cb_def_field.is_some(), "Combobox default search_label should resolve Label::Search(Some(..))");
    let cb_cus_field = els.iter().find(|e| e.path.contains("cb-cus-content") && e.label.as_deref() == Some("Eigene Suche"));
    assert!(cb_cus_field.is_some(), "Combobox explicit search_label must win");

    // TabStrip default TabWords vs explicit overrides.
    let tab = |strip: &str, key: &str| els.iter().find(|e| e.path.contains(strip) && e.path.ends_with(&format!("/{key}/pill"))).unwrap();
    assert_eq!(tab("tabs-def", "t-a").description.as_deref(), Some("Arbeitet"));
    assert_eq!(tab("tabs-def", "t-b").description.as_deref(), Some("Aufmerksamkeit"));
    assert_eq!(tab("tabs-def", "t-c").description.as_deref(), Some("Ungelesen"));
    assert_eq!(tab("tabs-def", "t-d").description.as_deref(), Some("Fehlgeschlagen"));
    assert_eq!(tab("tabs-def", "t-e").description.as_deref(), Some("Gespeichert"));
    let tab_close_def = els.iter().find(|e| e.path.contains("tabs-def") && e.path.contains("t-a/") && e.role == "button").unwrap();
    assert_eq!(tab_close_def.label.as_deref(), Some("Tab schließen"));
    assert_eq!(tab("tabs-cus", "t-x").description.as_deref(), Some("Läuft"));
    assert_eq!(tab("tabs-cus", "t-y").description.as_deref(), Some("Gesichert"));
    let tab_close_cus = els.iter().find(|e| e.path.contains("tabs-cus") && e.path.contains("t-x/") && e.role == "button").unwrap();
    assert_eq!(tab_close_cus.label.as_deref(), Some("Tab zu"));

    // ImageZoom controls (default vs custom).
    assert_eq!(by_path("iz-def").label.as_deref(), Some("Preview"));
    assert_eq!(els.iter().find(|e| e.path.contains("iz-def") && e.key.as_deref() == Some("image-preview-zoom-out")).unwrap().label.as_deref(), Some("Verkleinern"));
    assert_eq!(els.iter().find(|e| e.path.contains("iz-def") && e.key.as_deref() == Some("image-preview-zoom-in")).unwrap().label.as_deref(), Some("Vergrößern"));
    assert_eq!(els.iter().find(|e| e.path.contains("iz-def") && e.key.as_deref() == Some("image-preview-close")).unwrap().label.as_deref(), Some("Schließen"));
    assert!(els.iter().any(|e| e.path.contains("iz-def") && e.help.as_deref() == Some("Anpassen")));
    assert_eq!(els.iter().find(|e| e.path.contains("iz-cus") && e.key.as_deref() == Some("image-preview-zoom-out")).unwrap().label.as_deref(), Some("Kleiner"));
    assert_eq!(els.iter().find(|e| e.path.contains("iz-cus") && e.key.as_deref() == Some("image-preview-zoom-in")).unwrap().label.as_deref(), Some("Größer"));
    assert_eq!(els.iter().find(|e| e.path.contains("iz-cus") && e.key.as_deref() == Some("image-preview-close")).unwrap().label.as_deref(), Some("Weg"));

    // Stage zoom controls follow Label::ZoomIn / Label::ZoomOut.
    assert!(els.iter().any(|e| e.path.contains("stage") && e.label.as_deref() == Some("Vergrößern")));
    assert!(els.iter().any(|e| e.path.contains("stage") && e.label.as_deref() == Some("Verkleinern")));
}

#[test]
fn drawn_popup_menu_uses_context_menu_and_key_labels() {
    let _lock = lock_labels();
    install_german_labels();
    rune::set_labels(|l| match l {
        Label::ContextMenu => Some("Kontextmenü".into()),
        Label::Key("Ctrl") => Some("Strg".into()),
        Label::Key("Shift") => Some("Umschalt".into()),
        _ => None,
    });

    if rune::popup_menu_supported() {
        assert_eq!(rune::labels::label(Label::ContextMenu), "Kontextmenü");
        return;
    }

    use rune::{App, AppSpec, PopupItem, PopupMenu, PopupMenuRequest, Tx};
    use rune_kit::Menu;

    #[derive(Default)]
    struct Demo { popup: Option<PopupMenuRequest> }
    fn view(s: &Demo, _: &mut Cx<Demo>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        if let Some(req) = &s.popup {
            let _ = Menu::from_popup_menu("pm", req, |s: &mut Demo, picked, tx: &mut Tx| {
                s.popup = None;
                tx.resolve_popup_menu(picked);
            }).build(&k, &mut layer);
        }
        root(el().w_full().h_full(), layer)
    }
    let mut rt = App::new(AppSpec::new("kit-popup-labels", (400.0, 300.0), Demo::default, view))
        .on_popup_menu(|s: &mut Demo, req: PopupMenuRequest, _| s.popup = Some(req))
        .headless_runtime((400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| {
        let menu = PopupMenu::new().item(PopupItem::new("save", "Speichern").key_equivalent("ctrl+shift+s".parse().unwrap()));
        tx.popup_menu(menu, (40.0, 40.0), |_: &mut Demo, _, _| {});
    });
    rt.frame(0.0);
    let menu_el = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("pm-menu")).unwrap();
    assert_eq!(menu_el.label.as_deref(), Some("Kontextmenü"));
    let sc_el = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("shortcut")).unwrap();
    assert_eq!(sc_el.text.as_deref(), Some(if cfg!(target_os = "macos") { "⌃⇧S" } else { "Strg+Umschalt+S" }));
}

#[test]
fn sortable_list_actions_follow_global_move_labels_and_respect_per_list_override() {
    let _lock = lock_labels();
    rune::set_labels(|l| match l {
        Label::MoveUp => Some("Nach oben".into()),
        Label::MoveDown => Some("Nach unten".into()),
        _ => None,
    });

    use rune_kit::{SortableItem, SortableLabel, SortableList, SortableState};

    #[derive(Default)]
    struct S {
        def_state: SortableState,
        cus_state: SortableState,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let def_list = SortableList::new("s-def")
            .items([
                SortableItem::new("a", "DefFirst", el().h(24.0)),
                SortableItem::new("b", "DefSecond", el().h(24.0)),
            ])
            .state(&s.def_state, |s: &mut S| &mut s.def_state)
            .build(&k);
        let cus_list = SortableList::new("s-cus")
            .items([
                SortableItem::new("a", "CusFirst", el().h(24.0)),
                SortableItem::new("b", "CusSecond", el().h(24.0)),
            ])
            .state(&s.cus_state, |s: &mut S| &mut s.cus_state)
            .labels(|label| match label {
                SortableLabel::MoveUp => Some("Hoch".into()),
                SortableLabel::MoveDown => Some("   ".into()), // blank falls back to rune::Label
                _ => None,
            })
            .build(&k);
        col().size(240.0, 240.0).child(def_list).child(cus_list)
    }

    let mut rt = Runtime::new(S::default(), view, (240.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let tree = rt.accessibility_tree();
    let actions = |name: &str| -> Vec<String> {
        tree.nodes
            .iter()
            .find(|(_, n)| n.label() == Some(name))
            .map(|(_, n)| n.custom_actions().iter().map(|a| a.description.clone()).collect())
            .unwrap_or_default()
    };
    assert_eq!(actions("DefFirst"), vec!["Nach unten"]);
    assert_eq!(actions("DefSecond"), vec!["Nach oben"]);
    assert_eq!(actions("CusFirst"), vec!["Nach unten"]);
    assert_eq!(actions("CusSecond"), vec!["Hoch"]);
}

#[test]
fn find_bar_labels_follow_set_labels_and_respect_overrides() {
    let _lock = lock_labels();
    install_german_labels();

    struct S {
        q: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .child(FindBar::new(&s.q).matches(Some(1), 5).build(&k).key("fb-def"))
            .child(FindBar::new(&s.q).matches(None, 0).build(&k).key("fb-none"))
            .child(
                FindBar::new(&s.q)
                    .label("Im Chat suchen")
                    .status_text("Eigener Status")
                    .previous_label("Zurück")
                    .next_label("Weiter")
                    .close_label("Zu")
                    .build(&k)
                    .key("fb-cus"),
            )
    }

    let mut rt = Runtime::new(S { q: TextEdit::new("abc") }, view, (500.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let in_bar = |bar: &str, key: &str| {
        els.iter()
            .find(|e| e.path.contains(bar) && e.key.as_deref() == Some(key))
            .unwrap()
            .label
            .clone()
    };

    assert_eq!(els.iter().find(|e| e.key.as_deref() == Some("fb-def")).unwrap().label.as_deref(), Some("Suchen"));
    assert_eq!(in_bar("fb-def", "status").as_deref(), Some("2 von 5"));
    assert_eq!(in_bar("fb-def", "prev").as_deref(), Some("Vorheriger Treffer"));
    assert_eq!(in_bar("fb-def", "next").as_deref(), Some("Nächster Treffer"));
    assert_eq!(in_bar("fb-def", "close").as_deref(), Some("Schließen"));
    assert_eq!(in_bar("fb-none", "status").as_deref(), Some("Keine Treffer"));

    assert_eq!(els.iter().find(|e| e.key.as_deref() == Some("fb-cus")).unwrap().label.as_deref(), Some("Im Chat suchen"));
    assert_eq!(in_bar("fb-cus", "status").as_deref(), Some("Eigener Status"));
    assert_eq!(in_bar("fb-cus", "prev").as_deref(), Some("Zurück"));
    assert_eq!(in_bar("fb-cus", "next").as_deref(), Some("Weiter"));
    assert_eq!(in_bar("fb-cus", "close").as_deref(), Some("Zu"));
}

#[test]
fn code_editor_fold_labels_follow_set_labels_and_respect_overrides() {
    let _lock = lock_labels();
    install_german_labels();

    struct S {
        code: TextEdit,
        folds: Vec<FoldRange>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .child(
                CodeEditor::new(&s.code)
                    .width(Some(240.0))
                    .height(100.0)
                    .first_line(10)
                    .folds(&s.folds)
                    .on_edit(|st: &mut S| &mut st.code)
                    .on_fold_toggle(|_: &mut S, _, _| {})
                    .build(&k)
                    .key("ed-def"),
            )
            .child(
                CodeView::new("a\nb\nc\nd")
                    .width(Some(240.0))
                    .first_line(20)
                    .folds(&s.folds)
                    .fold_labels(|label| match label {
                        FoldLabel::Expand(line) => Some(format!("Eigener Ausklapp {line}")),
                        _ => None,
                    })
                    .on_fold_toggle(|_: &mut S, _, _| {})
                    .build(&k)
                    .key("cv-cus"),
            )
            .child(
                LineNumberGutter::new("a\nb\nc\nd")
                    .first_line(30)
                    .folds(&s.folds)
                    .on_fold_toggle(|_: &mut S, _, _| {})
                    .build(&k)
                    .key("lng-def"),
            )
    }

    let mut rt = Runtime::new(
        S {
            code: TextEdit::new("a\nb\nc\nd"),
            folds: vec![FoldRange::expanded(0, 1), FoldRange::collapsed(2, 3)],
        },
        view,
        (320.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let els = rt.elements();
    let in_host = |host: &str, key: &str| {
        els.iter()
            .find(|e| e.path.contains(host) && e.key.as_deref() == Some(key))
            .unwrap()
            .label
            .clone()
    };

    assert_eq!(in_host("ed-def", "fold-0").as_deref(), Some("Zeile 10 einklappen"));
    assert_eq!(in_host("ed-def", "fold-2").as_deref(), Some("Zeile 12 ausklappen"));
    assert_eq!(in_host("cv-cus", "fold-0").as_deref(), Some("Zeile 20 einklappen"));
    assert_eq!(in_host("cv-cus", "fold-2").as_deref(), Some("Eigener Ausklapp 22"));
    assert_eq!(in_host("lng-def", "fold-0").as_deref(), Some("Zeile 30 einklappen"));
    assert_eq!(in_host("lng-def", "fold-2").as_deref(), Some("Zeile 32 ausklappen"));
}

#[test]
fn table_resize_handle_follows_set_labels_and_column_label() {
    let _lock = lock_labels();

    struct S {
        table: TableState,
        keyboard_resize: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(false);
        col().size(480.0, 240.0).child(
            Table::new(
                |s: &S| &s.table,
                |s: &mut S| &mut s.table,
                |_| 2,
                |_, i| Cow::Owned(format!("r{i}")),
            )
            .keyboard_resize(s.keyboard_resize)
            .column(TableColumn::new("name", "Název").width(160.0))
            .column(TableColumn::new("num", "#").label("Row").width(80.0))
            .cell(|_, i, c| Cell::text(format!("{c}-{i}")))
            .build(s, &k)
            .h(240.0),
        )
    }

    fn find_splitter<'a>(
        v: &'a rune::rune_json::Value,
        name: &str,
    ) -> Option<&'a rune::rune_json::Value> {
        if v["role"] == "splitter" && v["name"] == name {
            return Some(v);
        }
        v["children"]
            .as_array()?
            .iter()
            .find_map(|c| find_splitter(c, name))
    }

    let mut rt = Runtime::new(
        S {
            table: TableState::new(),
            keyboard_resize: true,
        },
        view,
        (480.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    let en = find_splitter(&tree, "Resize Název").expect("default English label");
    assert_eq!(en["orientation"], "vertical");
    assert_eq!(
        en["description"],
        "Drag, or use Left and Right arrow keys; Enter fits or resets"
    );
    assert!(find_splitter(&tree, "Resize Row").is_some());

    rune::set_labels(|l| match l {
        Label::ResizeColumn(col) => Some(format!("Změnit šířku sloupce {col}")),
        Label::ResizeColumnHint => Some("Táhněte nebo použijte šipky".into()),
        _ => None,
    });
    rt.update(|_, _| {});
    rt.frame(1.0 / 60.0);
    let tree = rt.accessibility_json();
    let cs = find_splitter(&tree, "Změnit šířku sloupce Název").expect("localized label");
    assert_eq!(cs["description"], "Táhněte nebo použijte šipky");
    assert!(find_splitter(&tree, "Změnit šířku sloupce Row").is_some());

    // Hint description is omitted when keyboard_resize is false.
    rt.update(|s, _| s.keyboard_resize = false);
    rt.frame(2.0 / 60.0);
    let tree = rt.accessibility_json();
    let no_hint = find_splitter(&tree, "Změnit šířku sloupce Název").expect("localized no-hint");
    assert!(no_hint.get("description").is_none());
}
