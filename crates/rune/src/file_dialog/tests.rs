use super::*;
#[test]
fn options_default_to_add_to_recent_true_and_builder_toggles_it() {
    let default_opts = FileDialogOptions::default();
    assert!(default_opts.add_to_recent);

    let spread_opts = FileDialogOptions { title: "Subtitles".into(), ..Default::default() };
    assert!(spread_opts.add_to_recent);

    let private_opts = spread_opts.add_to_recent(false);
    assert!(!private_opts.add_to_recent);
    assert_eq!(private_opts.title, "Subtitles");

    let reenabled = private_opts.add_to_recent(true);
    assert!(reenabled.add_to_recent);
}

#[test]
fn headless_tree_json_records_add_to_recent_only_when_opted_out() {
    fn view(_: &Import, _: &mut Cx<Import>) -> El {
        el().key("private").size(80.0, 20.0).on_press(|_: &mut Import, tx: &mut Tx| {
            let options = FileDialogOptions { title: "Pick Subtitle".into(), ..Default::default() }
                .add_to_recent(false);
            tx.open_file(options, |s: &mut Import, result, _| s.answers.push(result.map_err(|e| e.0)));
        })
    }
    let mut rt = Runtime::new(Import::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    press(&mut rt);
    let (_, opts) = rt.file_dialog().expect("dialog should be open");
    assert!(!opts.add_to_recent);
    assert_eq!(
        rt.file_dialog_json().unwrap(),
        serde_json::json!({ "kind": "open", "title": "Pick Subtitle", "filters": [], "addToRecent": false })
    );
}

#[test]
fn options_default_to_allow_directories_false_and_builder_toggles_it() {
    let default_opts = FileDialogOptions::default();
    assert!(!default_opts.allow_directories);
    assert!(!FileDialogOptions::new().allow_directories);

    let spread_opts = FileDialogOptions { title: "Attach".into(), ..Default::default() };
    assert!(!spread_opts.allow_directories);

    let mixed_opts = spread_opts.allow_directories(true);
    assert!(mixed_opts.allow_directories);
    assert_eq!(mixed_opts.title, "Attach");

    let disabled_again = mixed_opts.allow_directories(false);
    assert!(!disabled_again.allow_directories);
}

#[test]
fn headless_tree_json_records_allow_directories_only_when_enabled() {
    fn view(_: &MultiImport, _: &mut Cx<MultiImport>) -> El {
        el().key("attach").size(80.0, 20.0).on_press(|_: &mut MultiImport, tx: &mut Tx| {
            let options = FileDialogOptions { title: "Attach".into(), ..Default::default() }
                .allow_directories(true);
            tx.open_files(options, |s: &mut MultiImport, result, _| {
                s.answers.push(result.map_err(|e| e.0));
            });
        })
    }
    let mut rt = Runtime::new(MultiImport::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    press_multi(&mut rt);
    let (_, opts) = rt.file_dialog().expect("dialog should be open");
    assert!(opts.allow_directories);
    assert_eq!(
        rt.file_dialog_json().unwrap(),
        serde_json::json!({
            "kind": "open",
            "multiple": true,
            "title": "Attach",
            "filters": [],
            "allowDirectories": true
        })
    );
}

#[test]
fn scripted_dialogs_preserve_order_unicode_paths_and_cancellation() {
    let path = PathBuf::from("/fixture/录音.wav");
    let dialogs = FileDialogs::scripted([
        ScriptedFileDialog { kind: FileDialogKind::Open, path: Some(path.clone()) },
        ScriptedFileDialog { kind: FileDialogKind::Save, path: None },
        ScriptedFileDialog { kind: FileDialogKind::Folder, path: Some("/fixture/Projects".into()) },
    ]);
    let options = FileDialogOptions::default().filter("Audio", &["wav", "flac"]);
    assert!(rune_core::task::block_on(dialogs.save(options.clone())).is_err());
    assert_eq!(rune_core::task::block_on(dialogs.open(options.clone())).unwrap(), Some(path));
    assert_eq!(rune_core::task::block_on(dialogs.clone().save(options.clone())).unwrap(), None);
    assert!(rune_core::task::block_on(dialogs.open(options.clone())).is_err(), "a folder fixture doesn't answer an Open");
    assert_eq!(rune_core::task::block_on(dialogs.open_folder(options.clone())).unwrap(), Some("/fixture/Projects".into()));
    assert!(rune_core::task::block_on(dialogs.open(options)).is_err());
}

use crate::{Cx, El, Env, Runtime, el};

#[derive(Default)]
struct Import { answers: Vec<Result<Option<PathBuf>, String>> }

fn import(_: &Import, _: &mut Cx<Import>) -> El {
    el().key("import").size(80.0, 20.0).on_press(|_: &mut Import, tx: &mut Tx| {
        let options = FileDialogOptions { title: "Import".into(), ..Default::default() }.filter("Export", &["json"]);
        tx.open_file(options, |s: &mut Import, result, _| s.answers.push(result.map_err(|e| e.0)));
    })
}

fn press(rt: &mut Runtime<Import>) {
    rt.pointer_down(10.0, 10.0);
    rt.pointer_up(10.0, 10.0);
    rt.frame(1.0 / 60.0);
}

#[test]
fn a_handlers_dialog_waits_open_and_its_answer_runs_on_a_later_frame() {
    let mut rt = Runtime::new(Import::default(), import, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    press(&mut rt);
    let (kind, options) = rt.file_dialog().expect("the press asked for a dialog");
    assert_eq!((kind, options.title.as_str(), options.filters.as_slice()), (FileDialogKind::Open, "Import", &[("Export".to_owned(), vec!["json".to_owned()])][..]));
    assert_eq!(rt.file_dialog_json().unwrap(), serde_json::json!({ "kind": "open", "title": "Import", "filters": [{ "name": "Export", "extensions": ["json"] }] }));
    rt.frame(2.0 / 60.0);
    assert!(rt.state.answers.is_empty() && rt.file_dialog().is_some(), "it stays open across frames");

    rt.resolve_file_dialog(Some("/exports/录音.json".into())).unwrap();
    assert!(rt.file_dialog().is_none() && rt.state.answers.is_empty(), "closed; the answer waits for a frame");
    assert!(rt.has_pending_input(), "so the host draws one");
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.answers, [Ok(Some("/exports/录音.json".into()))]);

    press(&mut rt);
    rt.resolve_file_dialog(None).unwrap();
    rt.frame(5.0 / 60.0);
    assert_eq!(rt.state.answers[1], Ok(None), "cancelling answers None");
    assert!(rt.resolve_file_dialog(None).is_err(), "nothing is open");
}

#[test]
fn a_folder_dialog_waits_open_as_a_folder_and_answers_with_the_folder() {
    fn view(_: &Import, _: &mut Cx<Import>) -> El {
        el().key("open").size(80.0, 20.0).on_press(|_: &mut Import, tx: &mut Tx| {
            let options = FileDialogOptions { title: "Open Project".into(), directory: Some("/work".into()), ..Default::default() };
            tx.open_folder(options, |s: &mut Import, result, _| s.answers.push(result.map_err(|e| e.0)));
        })
    }
    let mut rt = Runtime::new(Import::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    press(&mut rt);
    assert_eq!(rt.file_dialog().map(|(kind, o)| (kind, o.title.clone())), Some((FileDialogKind::Folder, "Open Project".into())));
    assert_eq!(rt.file_dialog_json().unwrap(), serde_json::json!({ "kind": "folder", "title": "Open Project", "filters": [], "directory": "/work" }));
    rt.resolve_file_dialog(Some("/work/notes".into())).unwrap();
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.answers, [Ok(Some("/work/notes".into()))]);
}

#[test]
fn a_second_dialog_while_one_is_open_is_refused_and_the_first_stays() {
    let mut rt = Runtime::new(Import::default(), import, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    press(&mut rt);
    press(&mut rt);
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.answers, [Err("a file dialog is already open".to_owned())]);
    rt.update(|_, tx| tx.save_file(FileDialogOptions::default(), |s: &mut Import, result, _| s.answers.push(result.map_err(|e| e.0))));
    rt.frame(4.0 / 60.0);
    assert_eq!(rt.state.answers.len(), 2, "an update's dialog too");
    assert_eq!(rt.file_dialog().map(|(kind, _)| kind), Some(FileDialogKind::Open));
    rt.resolve_file_dialog(Some("a.json".into())).unwrap();
    rt.frame(5.0 / 60.0);
    assert_eq!(rt.state.answers[2], Ok(Some("a.json".into())));

    rt.update(|_, tx| tx.save_file(FileDialogOptions { file_name: Some("out.json".into()), ..Default::default() }, |s: &mut Import, result, _| s.answers.push(result.map_err(|e| e.0))));
    assert_eq!(rt.file_dialog().map(|(kind, o)| (kind, o.file_name.clone())), Some((FileDialogKind::Save, Some("out.json".into()))), "once it closed the next opens");
}

#[test]
fn a_host_shows_the_dialog_once_and_answers_it_by_id() {
    let mut rt = Runtime::new(Import::default(), import, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    press(&mut rt);
    let (id, kind, multiple, _) = rt.take_file_dialog().expect("the host takes it");
    assert_eq!((kind, multiple), (FileDialogKind::Open, false));
    assert!(rt.take_file_dialog().is_none(), "showing, so not taken again");
    rt.answer_file_dialog(id, Err(FileDialogError("no portal".into())));
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.answers, [Err("no portal".to_owned())]);

    press(&mut rt);
    rt.refuse_file_dialog("unsupported");
    rt.frame(4.0 / 60.0);
    assert_eq!(rt.state.answers[1], Err("unsupported".to_owned()), "a host without dialogs refuses it");
}

#[test]
fn an_overlay_queues_and_resolves_file_dialogs() {
    let mut rt = Runtime::new(Import::default(), import, (200.0, 100.0), Env::new(true, 1.0));
    rt.host.native_overlay = true;
    rt.frame(0.0);
    press(&mut rt);
    assert!(rt.file_dialog().is_some(), "overlays leave a requested file dialog pending for their host");
    rt.resolve_file_dialog(Some(PathBuf::from("/overlay/picked.txt"))).unwrap();
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.answers, [Ok(Some(PathBuf::from("/overlay/picked.txt")))]);
}

#[test]
fn closing_or_hiding_cancels_open_and_queued_file_dialogs() {
    let mut rt = Runtime::new(Import::default(), import, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.open_file(FileDialogOptions::default(), |s: &mut Import, result, tx| {
            s.answers.push(result.map_err(|e| e.0));
            tx.save_file(FileDialogOptions::default(), |s: &mut Import, follow, _| {
                s.answers.push(follow.map_err(|e| e.0));
            });
        });
        tx.save_file(FileDialogOptions::default(), |s: &mut Import, result, _| {
            s.answers.push(result.map_err(|e| e.0));
        });
    });
    assert!(rt.file_dialog().is_some());
    rt.cancel_file_dialogs();
    assert!(rt.file_dialog().is_none());
    assert_eq!(
        rt.state.answers,
        [
            Err("a file dialog is already open".to_owned()),
            Ok(None),
            Ok(None),
        ],
        "queued answers, the open dialog, and a dialog asked for in its callback all settle before the host drops"
    );
}

#[test]
fn scripted_files_preserve_order_unicode_paths_and_cancellation() {
    let first = vec![PathBuf::from("/fixture/录音.csv"), PathBuf::from("/fixture/two.csv")];
    let dialogs = FileDialogs::scripted_files([Some(first.clone()), None, Some(vec![])]);
    let options = FileDialogOptions::default().filter("CSV", &["csv"]);
    assert!(rune_core::task::block_on(dialogs.open(options.clone())).is_err(), "multi fixture rejects single open");
    assert!(rune_core::task::block_on(dialogs.save(options.clone())).is_err());
    assert!(rune_core::task::block_on(dialogs.open_folder(options.clone())).is_err());
    assert_eq!(rune_core::task::block_on(dialogs.open_files(options.clone())).unwrap(), Some(first));
    assert_eq!(rune_core::task::block_on(dialogs.clone().open_files(options.clone())).unwrap(), None);
    assert_eq!(rune_core::task::block_on(dialogs.open_files(options.clone())).unwrap(), Some(vec![]));
    assert!(rune_core::task::block_on(dialogs.open_files(options.clone())).is_err(), "exhausted");

    let single = FileDialogs::scripted([ScriptedFileDialog { kind: FileDialogKind::Open, path: Some("/fixture/a.csv".into()) }]);
    assert!(rune_core::task::block_on(single.open_files(options)).is_err(), "single fixture rejects open_files");
}

#[test]
fn scripted_folders_preserve_order_unicode_paths_and_cancellation() {
    let first = vec![PathBuf::from("/fixture/项目"), PathBuf::from("/fixture/two")];
    let dialogs = FileDialogs::scripted_folders([Some(first.clone()), None, Some(vec![])]);
    let options = FileDialogOptions { title: "Add Folders".into(), ..Default::default() };
    assert!(rune_core::task::block_on(dialogs.open(options.clone())).is_err(), "multi-folder fixture rejects single open");
    assert!(rune_core::task::block_on(dialogs.open_files(options.clone())).is_err(), "multi-folder fixture rejects open_files");
    assert!(rune_core::task::block_on(dialogs.save(options.clone())).is_err());
    assert!(rune_core::task::block_on(dialogs.open_folder(options.clone())).is_err(), "multi-folder fixture rejects single open_folder");
    assert_eq!(rune_core::task::block_on(dialogs.open_folders(options.clone())).unwrap(), Some(first));
    assert_eq!(rune_core::task::block_on(dialogs.clone().open_folders(options.clone())).unwrap(), None);
    assert_eq!(rune_core::task::block_on(dialogs.open_folders(options.clone())).unwrap(), Some(vec![]));
    assert!(rune_core::task::block_on(dialogs.open_folders(options.clone())).is_err(), "exhausted");

    let single = FileDialogs::scripted([ScriptedFileDialog { kind: FileDialogKind::Folder, path: Some("/fixture/a".into()) }]);
    assert!(rune_core::task::block_on(single.open_folders(options.clone())).is_err(), "single folder fixture rejects open_folders");

    let files = FileDialogs::scripted_files([Some(vec![PathBuf::from("/fixture/a.csv")])]);
    assert!(rune_core::task::block_on(files.open_folders(options)).is_err(), "multi-file fixture rejects open_folders");
}

#[derive(Default)]
struct MultiImport { answers: Vec<Result<Option<Vec<PathBuf>>, String>> }

fn multi_import(_: &MultiImport, _: &mut Cx<MultiImport>) -> El {
    el().key("import").size(80.0, 20.0).on_press(|_: &mut MultiImport, tx: &mut Tx| {
        let options = FileDialogOptions { title: "Import CSVs".into(), ..Default::default() }.filter("CSV", &["csv"]);
        tx.open_files(options, |s: &mut MultiImport, result, _| s.answers.push(result.map_err(|e| e.0)));
    })
}

fn press_multi(rt: &mut Runtime<MultiImport>) {
    rt.pointer_down(10.0, 10.0);
    rt.pointer_up(10.0, 10.0);
    rt.frame(1.0 / 60.0);
}

#[test]
fn an_open_files_dialog_picks_several_and_a_cancel_picks_none() {
    let mut rt = Runtime::new(MultiImport::default(), multi_import, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.file_dialog_multiple());
    press_multi(&mut rt);
    let (kind, options) = rt.file_dialog().expect("the press asked for a dialog");
    assert_eq!((kind, rt.file_dialog_multiple(), options.title.as_str()), (FileDialogKind::Open, true, "Import CSVs"));
    assert_eq!(
        rt.file_dialog_json().unwrap(),
        serde_json::json!({ "kind": "open", "multiple": true, "title": "Import CSVs", "filters": [{ "name": "CSV", "extensions": ["csv"] }] })
    );
    rt.frame(2.0 / 60.0);
    assert!(rt.state.answers.is_empty() && rt.file_dialog_multiple(), "it stays open across frames");

    let picked = vec![PathBuf::from("/exports/录音.csv"), PathBuf::from("/exports/two.csv")];
    rt.resolve_file_dialog_files(Some(picked.clone())).unwrap();
    assert!(rt.file_dialog().is_none() && !rt.file_dialog_multiple() && rt.state.answers.is_empty());
    assert!(rt.has_pending_input());
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.answers, [Ok(Some(picked))]);

    press_multi(&mut rt);
    rt.resolve_file_dialog_files(None).unwrap();
    rt.frame(5.0 / 60.0);
    assert_eq!(rt.state.answers[1], Ok(None), "resolve_file_dialog_files(None) cancels");

    press_multi(&mut rt);
    rt.resolve_file_dialog(None).unwrap();
    rt.frame(7.0 / 60.0);
    assert_eq!(rt.state.answers[2], Ok(None), "resolve_file_dialog(None) cancels a multi-file dialog too");
    assert!(rt.resolve_file_dialog_files(None).is_err(), "nothing is open");
}

#[test]
fn a_dialog_for_one_file_answered_with_several_gets_the_first_and_vice_versa() {
    let mut single = Runtime::new(Import::default(), import, (200.0, 100.0), Env::new(true, 1.0));
    single.frame(0.0);
    press(&mut single);
    assert!(!single.file_dialog_multiple());
    single.resolve_file_dialog_files(Some(vec!["/a.json".into(), "/b.json".into()])).unwrap();
    single.frame(2.0 / 60.0);
    assert_eq!(single.state.answers, [Ok(Some("/a.json".into()))]);

    press(&mut single);
    single.resolve_file_dialog_files(Some(vec![])).unwrap();
    single.frame(4.0 / 60.0);
    assert_eq!(single.state.answers[1], Ok(None), "an empty paths list answers a single-file dialog with None");

    let mut multi = Runtime::new(MultiImport::default(), multi_import, (200.0, 100.0), Env::new(true, 1.0));
    multi.frame(0.0);
    press_multi(&mut multi);
    multi.resolve_file_dialog(Some("/only.csv".into())).unwrap();
    multi.frame(2.0 / 60.0);
    assert_eq!(multi.state.answers, [Ok(Some(vec!["/only.csv".into()]))]);

    press_multi(&mut multi);
    multi.resolve_file_dialog_files(Some(vec![])).unwrap();
    multi.frame(4.0 / 60.0);
    assert_eq!(multi.state.answers[1], Ok(Some(vec![])));
}

#[test]
fn concurrent_host_overlay_and_cancel_paths_work_for_open_files() {
    let mut rt = Runtime::new(MultiImport::default(), multi_import, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    press_multi(&mut rt);
    press_multi(&mut rt);
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.answers, [Err("a file dialog is already open".to_owned())]);
    assert!(rt.file_dialog_multiple(), "the first multi-file dialog stays open");

    let (id, kind, multiple, _) = rt.take_file_dialog().expect("the host takes it");
    assert_eq!((kind, multiple), (FileDialogKind::Open, true));
    assert!(rt.take_file_dialog().is_none(), "showing, so not taken again");
    rt.answer_file_dialog(id, Err(FileDialogError("no portal".into())));
    rt.frame(4.0 / 60.0);
    assert_eq!(rt.state.answers[1], Err("no portal".to_owned()));

    press_multi(&mut rt);
    rt.refuse_file_dialog("unsupported");
    rt.frame(6.0 / 60.0);
    assert_eq!(rt.state.answers[2], Err("unsupported".to_owned()));

    press_multi(&mut rt);
    rt.cancel_file_dialogs();
    assert!(rt.file_dialog().is_none());
    assert_eq!(rt.state.answers[3], Ok(None));

    let mut ov = Runtime::new(MultiImport::default(), multi_import, (200.0, 100.0), Env::new(true, 1.0));
    ov.host.native_overlay = true;
    ov.frame(0.0);
    press_multi(&mut ov);
    assert!(ov.file_dialog().is_some());
    assert!(ov.file_dialog_multiple());
    ov.resolve_file_dialog_files(Some(vec![PathBuf::from("/overlay/a.csv"), PathBuf::from("/overlay/b.csv")])).unwrap();
    ov.frame(2.0 / 60.0);
    assert_eq!(
        ov.state.answers,
        [Ok(Some(vec![PathBuf::from("/overlay/a.csv"), PathBuf::from("/overlay/b.csv")]))]
    );
}

#[test]
fn an_open_folders_dialog_picks_several_and_a_cancel_picks_none() {
    fn view(_: &MultiImport, _: &mut Cx<MultiImport>) -> El {
        el().key("folders").size(80.0, 20.0).on_press(|_: &mut MultiImport, tx: &mut Tx| {
            let options = FileDialogOptions {
                title: "Add Folders".into(),
                directory: Some("/work".into()),
                ..Default::default()
            };
            tx.open_folders(options, |s: &mut MultiImport, result, _| s.answers.push(result.map_err(|e| e.0)));
        })
    }
    let mut rt = Runtime::new(MultiImport::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.file_dialog_multiple());
    press_multi(&mut rt);
    let (kind, options) = rt.file_dialog().expect("the press asked for a folder dialog");
    assert_eq!((kind, rt.file_dialog_multiple(), options.title.as_str()), (FileDialogKind::Folder, true, "Add Folders"));
    assert_eq!(
        rt.file_dialog_json().unwrap(),
        serde_json::json!({ "kind": "folder", "multiple": true, "title": "Add Folders", "filters": [], "directory": "/work" })
    );
    rt.frame(2.0 / 60.0);
    assert!(rt.state.answers.is_empty() && rt.file_dialog_multiple(), "it stays open across frames");

    let picked = vec![PathBuf::from("/work/项目"), PathBuf::from("/work/b")];
    rt.resolve_file_dialog_files(Some(picked.clone())).unwrap();
    assert!(rt.file_dialog().is_none() && !rt.file_dialog_multiple() && rt.state.answers.is_empty());
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.answers, [Ok(Some(picked))]);

    press_multi(&mut rt);
    rt.resolve_file_dialog_files(None).unwrap();
    rt.frame(5.0 / 60.0);
    assert_eq!(rt.state.answers[1], Ok(None), "resolve_file_dialog_files(None) cancels");

    press_multi(&mut rt);
    rt.resolve_file_dialog(None).unwrap();
    rt.frame(7.0 / 60.0);
    assert_eq!(rt.state.answers[2], Ok(None), "resolve_file_dialog(None) cancels open_folders too");

    press_multi(&mut rt);
    rt.resolve_file_dialog(Some("/work/only".into())).unwrap();
    rt.frame(9.0 / 60.0);
    assert_eq!(rt.state.answers[3], Ok(Some(vec!["/work/only".into()])));

    press_multi(&mut rt);
    press_multi(&mut rt);
    rt.frame(12.0 / 60.0);
    assert_eq!(rt.state.answers[4], Err("a file dialog is already open".to_owned()));
    let (id, kind, multiple, _) = rt.take_file_dialog().expect("the host takes open_folders");
    assert_eq!((kind, multiple), (FileDialogKind::Folder, true));
    rt.answer_file_dialog(id, Ok(DialogAnswer::Many(Some(vec!["/work/c".into(), "/work/d".into()]))));
    rt.frame(13.0 / 60.0);
    assert_eq!(rt.state.answers[5], Ok(Some(vec!["/work/c".into(), "/work/d".into()])));

    press_multi(&mut rt);
    rt.cancel_file_dialogs();
    assert!(rt.file_dialog().is_none());
    assert_eq!(rt.state.answers[6], Ok(None));

    let mut ov = Runtime::new(MultiImport::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    ov.host.native_overlay = true;
    ov.frame(0.0);
    press_multi(&mut ov);
    assert_eq!(ov.file_dialog().map(|(k, _)| k), Some(FileDialogKind::Folder));
    assert!(ov.file_dialog_multiple());
    ov.resolve_file_dialog_files(Some(vec![PathBuf::from("/overlay/dir-a"), PathBuf::from("/overlay/dir-b")])).unwrap();
    ov.frame(2.0 / 60.0);
    assert_eq!(
        ov.state.answers,
        [Ok(Some(vec![PathBuf::from("/overlay/dir-a"), PathBuf::from("/overlay/dir-b")]))]
    );
}

#[test]
fn options_new_and_filter_patterns_handle_mime_and_extensions() {
    let options = FileDialogOptions::new().filter("Images", &["image/*"]);
    assert_eq!(options.title, "");
    assert!(options.add_to_recent);
    assert_eq!(options.filters, vec![("Images".to_owned(), vec!["image/*".to_owned()])]);

    #[cfg(not(target_arch = "wasm32"))]
    {
        use super::filter::{FilterPattern, extension_only_filter, parse_filter_pattern};

        assert_eq!(parse_filter_pattern("image/*"), Some(FilterPattern::Mime("image/*".into())));
        assert_eq!(parse_filter_pattern("IMAGE/PNG"), Some(FilterPattern::Mime("image/png".into())));
        assert_eq!(
            parse_filter_pattern("image/svg+xml"),
            Some(FilterPattern::Mime("image/svg+xml".into()))
        );
        assert_eq!(parse_filter_pattern("png"), Some(FilterPattern::Extension("png".into())));
        assert_eq!(parse_filter_pattern("*.jpg"), Some(FilterPattern::Extension("jpg".into())));
        assert_eq!(parse_filter_pattern("*"), Some(FilterPattern::Wildcard));
        assert_eq!(parse_filter_pattern("*/*"), Some(FilterPattern::Wildcard));
        assert_eq!(parse_filter_pattern(""), None);
        assert_eq!(parse_filter_pattern("image/"), None);
        assert_eq!(parse_filter_pattern("/png"), None);
        assert_eq!(parse_filter_pattern("a/b/c"), None);
        assert_eq!(parse_filter_pattern("text/plain; charset=utf-8"), None);
        assert_eq!(parse_filter_pattern("png\0txt"), None);

        // macOS extension-only filtering strips MIME entries and preserves plain extensions.
        assert!(extension_only_filter(&["image/*".into()]).is_empty());
        assert_eq!(
            extension_only_filter(&["image/*".into(), "png".into(), ".jpg".into(), "*.webp".into()]),
            vec!["png".to_owned(), "jpg".to_owned(), "webp".to_owned()]
        );
        assert_eq!(extension_only_filter(&["*".into()]), vec!["*".to_owned()]);
    }
}

#[test]
fn filter_label_option_defaults_none_and_serializes_when_set() {
    let default_opts = FileDialogOptions::default();
    assert_eq!(default_opts.filter_label, None);
    let labeled = FileDialogOptions::new()
        .filter("HRT", &["hrt"])
        .filter_label("Export format:");
    assert_eq!(labeled.filter_label.as_deref(), Some("Export format:"));

    fn view(_: &Import, _: &mut Cx<Import>) -> El {
        el().key("save").size(80.0, 20.0).on_press(|_: &mut Import, tx: &mut Tx| {
            let options = FileDialogOptions { title: "Export".into(), ..Default::default() }
                .filter("HRT", &["hrt"])
                .filter("DXF", &["dxf"])
                .filter_label("Output format:");
            tx.save_file_with_filter(options, |_: &mut Import, _, _| {});
        })
    }
    let mut rt = Runtime::new(Import::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    press(&mut rt);
    assert_eq!(
        rt.file_dialog_json().unwrap(),
        serde_json::json!({
            "kind": "save",
            "title": "Export",
            "filters": [
                { "name": "HRT", "extensions": ["hrt"] },
                { "name": "DXF", "extensions": ["dxf"] }
            ],
            "filterLabel": "Output format:"
        })
    );
}

#[test]
fn custom_label_and_message_options_default_none_and_serialize_when_set() {
    let default_opts = FileDialogOptions::default();
    assert_eq!(default_opts.confirm_label, None);
    assert_eq!(default_opts.name_field_label, None);
    assert_eq!(default_opts.message, None);

    let spread_opts = FileDialogOptions { title: "Export".into(), ..Default::default() };
    assert_eq!(spread_opts.confirm_label, None);
    assert_eq!(spread_opts.name_field_label, None);
    assert_eq!(spread_opts.message, None);

    let built = FileDialogOptions::new()
        .confirm_label("Exporter")
        .name_field_label("Nom du fichier :")
        .message("Choisissez un emplacement.");
    assert_eq!(built.confirm_label.as_deref(), Some("Exporter"));
    assert_eq!(built.name_field_label.as_deref(), Some("Nom du fichier :"));
    assert_eq!(built.message.as_deref(), Some("Choisissez un emplacement."));

    fn view(_: &Import, _: &mut Cx<Import>) -> El {
        el().key("save").size(80.0, 20.0).on_press(|_: &mut Import, tx: &mut Tx| {
            let options = FileDialogOptions { title: "Exporter".into(), ..Default::default() }
                .confirm_label("Enregistrer")
                .name_field_label("Nom :")
                .message("Sélectionnez le dossier de destination.");
            tx.save_file(options, |_: &mut Import, _, _| {});
        })
    }
    let mut rt = Runtime::new(Import::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    press(&mut rt);
    assert_eq!(
        rt.file_dialog_json().unwrap(),
        serde_json::json!({
            "kind": "save",
            "title": "Exporter",
            "filters": [],
            "confirmLabel": "Enregistrer",
            "nameFieldLabel": "Nom :",
            "message": "Sélectionnez le dossier de destination."
        })
    );
}

#[test]
fn scripted_saves_deliver_filter_index_normalize_oob_and_check_kind() {
    let options = FileDialogOptions::new()
        .filter("HRT", &["hrt"])
        .filter("NCZ", &["ncz"])
        .filter("DXF", &["dxf"]);

    let dialogs = FileDialogs::scripted_saves([
        Some(SaveFileChoice { path: PathBuf::from("/out/plan.ncz"), filter_index: Some(1) }),
        Some(SaveFileChoice { path: PathBuf::from("/out/plan.dxf"), filter_index: Some(99) }),
        Some(SaveFileChoice { path: PathBuf::from("/out/plain"), filter_index: None }),
        None,
        Some(SaveFileChoice { path: PathBuf::from("/out/compat.hrt"), filter_index: Some(0) }),
    ]);

    assert!(rune_core::task::block_on(dialogs.open(options.clone())).is_err(), "wrong kind must not pop");
    assert_eq!(
        rune_core::task::block_on(dialogs.save_with_filter(options.clone())).unwrap(),
        Some(SaveFileChoice { path: PathBuf::from("/out/plan.ncz"), filter_index: Some(1) })
    );
    assert_eq!(
        rune_core::task::block_on(dialogs.save_with_filter(options.clone())).unwrap(),
        Some(SaveFileChoice { path: PathBuf::from("/out/plan.dxf"), filter_index: None }),
        "out-of-range filter_index normalizes to None"
    );
    assert_eq!(
        rune_core::task::block_on(dialogs.save_with_filter(options.clone())).unwrap(),
        Some(SaveFileChoice { path: PathBuf::from("/out/plain"), filter_index: None })
    );
    assert_eq!(rune_core::task::block_on(dialogs.save_with_filter(options.clone())).unwrap(), None);
    assert_eq!(
        rune_core::task::block_on(dialogs.save(options.clone())).unwrap(),
        Some(PathBuf::from("/out/compat.hrt")),
        "existing FileDialogs::save reads scripted_saves seamlessly"
    );
    assert!(rune_core::task::block_on(dialogs.save_with_filter(options.clone())).is_err(), "exhausted");

    // Empty options.filters normalizes any index to None.
    let no_filters = FileDialogs::scripted_saves([Some(SaveFileChoice {
        path: PathBuf::from("/out/a"),
        filter_index: Some(0),
    })]);
    assert_eq!(
        rune_core::task::block_on(no_filters.save_with_filter(FileDialogOptions::default())).unwrap(),
        Some(SaveFileChoice { path: PathBuf::from("/out/a"), filter_index: None })
    );

    // Existing FileDialogs::scripted works with save_with_filter (filter_index = None).
    let legacy = FileDialogs::scripted([
        ScriptedFileDialog { kind: FileDialogKind::Open, path: Some("/in/a".into()) },
        ScriptedFileDialog { kind: FileDialogKind::Save, path: Some("/out/legacy.hrt".into()) },
    ]);
    assert!(rune_core::task::block_on(legacy.save_with_filter(options.clone())).is_err());
    assert_eq!(rune_core::task::block_on(legacy.open(options.clone())).unwrap(), Some(PathBuf::from("/in/a")));
    assert_eq!(
        rune_core::task::block_on(legacy.save_with_filter(options)).unwrap(),
        Some(SaveFileChoice { path: PathBuf::from("/out/legacy.hrt"), filter_index: None })
    );
}

#[test]
fn tx_save_file_with_filter_and_headless_resolver_cover_index_oob_and_cancel() {
    #[derive(Default)]
    struct Export {
        answers: Vec<Result<Option<SaveFileChoice>, String>>,
        legacy: Vec<Result<Option<PathBuf>, String>>,
    }

    fn view(_: &Export, _: &mut Cx<Export>) -> El {
        el().key("export").size(80.0, 20.0).on_press(|_: &mut Export, tx: &mut Tx| {
            let options = FileDialogOptions { title: "Save As".into(), ..Default::default() }
                .filter("HRT", &["hrt"])
                .filter("NCZ", &["ncz"])
                .filter("DXF", &["dxf"]);
            tx.save_file_with_filter(options, |s: &mut Export, result, _| {
                s.answers.push(result.map_err(|e| e.0));
            });
        })
    }

    let mut rt = Runtime::new(Export::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.resolve_save_file_dialog(None).is_err(), "no dialog open");

    // 1. Valid filter index.
    rt.update(|_, tx| {
        let opts = FileDialogOptions::new().filter("HRT", &["hrt"]).filter("NCZ", &["ncz"]).filter("DXF", &["dxf"]);
        tx.save_file_with_filter(opts, |s: &mut Export, r, _| s.answers.push(r.map_err(|e| e.0)));
    });
    assert_eq!(rt.file_dialog().map(|(k, _)| k), Some(FileDialogKind::Save));
    rt.resolve_save_file_dialog(Some(SaveFileChoice {
        path: PathBuf::from("/exports/part"),
        filter_index: Some(2),
    })).unwrap();
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.answers[0],
        Ok(Some(SaveFileChoice { path: PathBuf::from("/exports/part"), filter_index: Some(2) }))
    );

    // 2. Out-of-range filter index normalizes to None.
    rt.update(|_, tx| {
        let opts = FileDialogOptions::new().filter("HRT", &["hrt"]).filter("NCZ", &["ncz"]);
        tx.save_file_with_filter(opts, |s: &mut Export, r, _| s.answers.push(r.map_err(|e| e.0)));
    });
    rt.resolve_save_file_dialog(Some(SaveFileChoice {
        path: PathBuf::from("/exports/oob"),
        filter_index: Some(5),
    })).unwrap();
    rt.frame(2.0 / 60.0);
    assert_eq!(
        rt.state.answers[1],
        Ok(Some(SaveFileChoice { path: PathBuf::from("/exports/oob"), filter_index: None }))
    );

    // 3. Cancellation via resolve_save_file_dialog(None).
    rt.update(|_, tx| {
        let opts = FileDialogOptions::new().filter("HRT", &["hrt"]);
        tx.save_file_with_filter(opts, |s: &mut Export, r, _| s.answers.push(r.map_err(|e| e.0)));
    });
    rt.resolve_save_file_dialog(None).unwrap();
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.answers[2], Ok(None));

    // 4. Legacy resolve_file_dialog yields filter_index: None for save_file_with_filter.
    rt.update(|_, tx| {
        let opts = FileDialogOptions::new().filter("HRT", &["hrt"]);
        tx.save_file_with_filter(opts, |s: &mut Export, r, _| s.answers.push(r.map_err(|e| e.0)));
    });
    rt.resolve_file_dialog(Some(PathBuf::from("/exports/plain.hrt"))).unwrap();
    rt.frame(4.0 / 60.0);
    assert_eq!(
        rt.state.answers[3],
        Ok(Some(SaveFileChoice { path: PathBuf::from("/exports/plain.hrt"), filter_index: None }))
    );

    // 5. resolve_save_file_dialog works with legacy tx.save_file (delivers path only).
    rt.update(|_, tx| {
        let opts = FileDialogOptions::new().filter("HRT", &["hrt"]).filter("DXF", &["dxf"]);
        tx.save_file(opts, |s: &mut Export, r, _| s.legacy.push(r.map_err(|e| e.0)));
    });
    rt.resolve_save_file_dialog(Some(SaveFileChoice {
        path: PathBuf::from("/exports/legacy.dxf"),
        filter_index: Some(1),
    })).unwrap();
    rt.frame(5.0 / 60.0);
    assert_eq!(rt.state.legacy, [Ok(Some(PathBuf::from("/exports/legacy.dxf")))]);

    // 6. Error propagation (refuse) and window cancellation.
    rt.update(|_, tx| {
        tx.save_file_with_filter(FileDialogOptions::new(), |s: &mut Export, r, _| s.answers.push(r.map_err(|e| e.0)));
    });
    rt.refuse_file_dialog("unsupported");
    rt.frame(6.0 / 60.0);
    assert_eq!(rt.state.answers[4], Err("unsupported".to_owned()));

    rt.update(|_, tx| {
        tx.save_file_with_filter(FileDialogOptions::new(), |s: &mut Export, r, _| s.answers.push(r.map_err(|e| e.0)));
    });
    rt.cancel_file_dialogs();
    assert_eq!(rt.state.answers[5], Ok(None));

    // 7. DialogAnswer::Saved cross-conversions preserve path and presence.
    let saved = DialogAnswer::Saved(Some(SaveFileChoice {
        path: PathBuf::from("/tmp/x.dxf"),
        filter_index: Some(1),
    }));
    assert!(saved.is_some());
    assert_eq!(saved.clone().into_single(), Some(PathBuf::from("/tmp/x.dxf")));
    assert_eq!(saved.clone().into_many(), Some(vec![PathBuf::from("/tmp/x.dxf")]));
    assert_eq!(saved.clone().into_handle().and_then(|h| h.path().map(PathBuf::from)), Some(PathBuf::from("/tmp/x.dxf")));
    assert_eq!(saved.into_handles().map(|v| v.len()), Some(1));
    assert!(!DialogAnswer::Saved(None).is_some());
}

#[test]
fn file_dialog_checkbox_builders_choice_and_headless_round_trip() {
    use std::pin::pin;
    use std::task::{Context, Poll};

    fn poll_ready<T>(fut: impl std::future::Future<Output = T>) -> T {
        let mut fut = pin!(fut);
        let mut cx = Context::from_waker(std::task::Waker::noop());
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(val) => val,
            Poll::Pending => panic!("scripted file dialog must resolve immediately"),
        }
    }

    // 1. Builders on FileDialogOptions and FileDialogRequest + FileDialogChoice::is_checked.
    let opts = FileDialogOptions::new()
        .checkbox("readonly", "Open read-only", false)
        .checkbox("hidden", "Include hidden files", true);
    assert_eq!(opts.checkboxes.len(), 2);
    assert_eq!(
        opts.checkboxes[0],
        FileDialogCheckbox { id: "readonly".into(), label: "Open read-only".into(), checked: false }
    );
    let req_open = FileDialogRequest::open(opts.clone()).multiple(true);
    assert_eq!(req_open.kind, FileDialogKind::Open);
    assert!(req_open.multiple);
    let req_files = FileDialogRequest::open_files(FileDialogOptions::new()).checkbox("a", "A", true);
    assert_eq!((req_files.kind, req_files.multiple, req_files.options.checkboxes.len()), (FileDialogKind::Open, true, 1));
    let req_folder = FileDialogRequest::open_folder(FileDialogOptions::new());
    assert_eq!((req_folder.kind, req_folder.multiple), (FileDialogKind::Folder, false));
    let req_folders = FileDialogRequest::open_folders(FileDialogOptions::new());
    assert_eq!((req_folders.kind, req_folders.multiple), (FileDialogKind::Folder, true));
    let req_save = FileDialogRequest::save(FileDialogOptions::new().filter("CSV", &["csv"]))
        .checkbox("headers", "Include headers", true);
    assert_eq!((req_save.kind, req_save.multiple), (FileDialogKind::Save, false));

    let sample = FileDialogChoice::new(
        vec![PathBuf::from("/exports/a.csv")],
        Some(0),
        vec!["headers".into()],
    );
    assert!(sample.is_checked("headers"));
    assert!(!sample.is_checked("readonly"));

    // 2. FileDialogs::show with scripted_choices and scripted fallback defaults.
    let dialogs = FileDialogs::scripted_choices([
        (
            FileDialogKind::Save,
            false,
            Some(FileDialogChoice::new(
                vec![PathBuf::from("/exports/out.csv")],
                Some(0),
                vec!["headers".into(), "unknown".into()],
            )),
        ),
        (FileDialogKind::Save, false, None),
    ]);
    let save_ans = poll_ready(dialogs.show(req_save.clone())).unwrap().expect("choice");
    assert_eq!(save_ans.paths, vec![PathBuf::from("/exports/out.csv")]);
    assert_eq!(save_ans.filter_index, Some(0));
    assert_eq!(save_ans.checked, vec!["headers".to_owned()]);
    assert!(save_ans.is_checked("headers"));
    assert!(!save_ans.is_checked("unknown"));
    assert_eq!(poll_ready(dialogs.show(req_save.clone())).unwrap(), None);

    let fallback = FileDialogs::scripted([ScriptedFileDialog {
        kind: FileDialogKind::Open,
        path: Some(PathBuf::from("/work/doc.txt")),
    }]);
    let default_ans = poll_ready(fallback.show(FileDialogRequest::open(opts.clone())))
        .unwrap()
        .expect("default choice");
    assert_eq!(default_ans.paths, vec![PathBuf::from("/work/doc.txt")]);
    assert_eq!(default_ans.checked, vec!["hidden".to_owned()]);
    assert!(default_ans.is_checked("hidden"));
    assert!(!default_ans.is_checked("readonly"));

    // 3. Tx::show_file_dialog + --tree JSON checkboxes + Runtime::resolve_file_dialog_choice.
    struct State {
        answers: Vec<Result<Option<FileDialogChoice>, String>>,
    }
    let mut rt = Runtime::new(State { answers: Vec::new() }, |_: &State, _: &mut Cx<State>| el(), (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.resolve_file_dialog_choice(None).is_err(), "no dialog open");

    rt.update(|_, tx| {
        let req = FileDialogRequest::save(
            FileDialogOptions { title: "Export".into(), ..Default::default() }
                .filter("CSV", &["csv"])
                .filter("JSON", &["json"]),
        )
        .checkbox("headers", "Include headers", true)
        .checkbox("compress", "Compress output", false);
        tx.show_file_dialog(req, |s: &mut State, res, _| s.answers.push(res.map_err(|e| e.0)));
    });
    let tree = rt.file_dialog_json().expect("dialog visible in --tree");
    assert_eq!(tree["kind"], "save");
    assert_eq!(
        tree["checkboxes"],
        serde_json::json!([
            { "id": "headers", "label": "Include headers", "checked": true },
            { "id": "compress", "label": "Compress output", "checked": false },
        ])
    );

    rt.resolve_file_dialog_choice(Some(FileDialogChoice::new(
        vec![PathBuf::from("/exports/report.json")],
        Some(1),
        vec!["compress".into(), "bogus".into(), "compress".into()],
    )))
    .unwrap();
    rt.frame(1.0 / 60.0);
    let choice = rt.state.answers[0].as_ref().unwrap().as_ref().unwrap();
    assert_eq!(choice.paths, vec![PathBuf::from("/exports/report.json")]);
    assert_eq!(choice.filter_index, Some(1));
    assert_eq!(choice.checked, vec!["compress".to_owned()]);
    assert!(choice.is_checked("compress"));
    assert!(!choice.is_checked("headers"));

    // 4. Out-of-range filter_index on Open is normalized to None; legacy resolve_file_dialog
    // preserves initial checkbox defaults; None cancels.
    rt.update(|_, tx| {
        tx.show_file_dialog(FileDialogRequest::open(opts.clone()), |s: &mut State, res, _| {
            s.answers.push(res.map_err(|e| e.0));
        });
    });
    rt.resolve_file_dialog_choice(Some(FileDialogChoice::new(
        vec![PathBuf::from("/work/a.txt")],
        Some(0),
        vec!["readonly".into()],
    )))
    .unwrap();
    rt.frame(2.0 / 60.0);
    let open_choice = rt.state.answers[1].as_ref().unwrap().as_ref().unwrap();
    assert_eq!(open_choice.filter_index, None);
    assert_eq!(open_choice.checked, vec!["readonly".to_owned()]);

    rt.update(|_, tx| {
        tx.show_file_dialog(FileDialogRequest::open(opts.clone()), |s: &mut State, res, _| {
            s.answers.push(res.map_err(|e| e.0));
        });
    });
    rt.resolve_file_dialog(Some(PathBuf::from("/work/default.txt"))).unwrap();
    rt.frame(3.0 / 60.0);
    let legacy_choice = rt.state.answers[2].as_ref().unwrap().as_ref().unwrap();
    assert_eq!(legacy_choice.checked, vec!["hidden".to_owned()]);

    rt.update(|_, tx| {
        tx.show_file_dialog(FileDialogRequest::open_folder(opts.clone()), |s: &mut State, res, _| {
            s.answers.push(res.map_err(|e| e.0));
        });
    });
    rt.resolve_file_dialog_choice(None).unwrap();
    rt.frame(4.0 / 60.0);
    assert_eq!(rt.state.answers[3], Ok(None));

    // 5. Script JSON round-trip with optional "checked" field.
    let parsed = crate::tooling::try_parse_script(serde_json::json!([
        { "t": 0.1, "type": "file-dialog", "path": "/work/scripted.txt", "checked": ["readonly", "hidden"] }
    ])).unwrap();
    rt.update(|_, tx| {
        tx.show_file_dialog(FileDialogRequest::open(opts.clone()), |s: &mut State, res, _| {
            s.answers.push(res.map_err(|e| e.0));
        });
    });
    let crate::tooling::Kind::FileDialogChoice(ref scripted_choice) = parsed[0].kind else {
        panic!("expected Kind::FileDialogChoice");
    };
    rt.resolve_file_dialog_choice(Some(scripted_choice.clone())).unwrap();
    rt.frame(5.0 / 60.0);
    let round_trip = rt.state.answers[4].as_ref().unwrap().as_ref().unwrap();
    assert_eq!(round_trip.paths, vec![PathBuf::from("/work/scripted.txt")]);
    assert_eq!(round_trip.checked, vec!["readonly".to_owned(), "hidden".to_owned()]);

    // 6. Single-selection normalization (truncate >1 paths, empty paths -> Ok(None)) and
    // --tree checkbox sanitization (invalid/duplicate checkboxes filtered out).
    let noisy = FileDialogOptions::new()
        .checkbox("", "Empty ID", true)
        .checkbox("blank", "   ", true)
        .checkbox("bad\0id", "Nul ID", true)
        .checkbox("readonly", "Open read-only", false)
        .checkbox("readonly", "Duplicate", true);
    rt.update(|_, tx| {
        tx.show_file_dialog(FileDialogRequest::open(noisy.clone()), |s: &mut State, res, _| s.answers.push(res.map_err(|e| e.0)));
    });
    assert_eq!(
        rt.file_dialog_json().unwrap()["checkboxes"],
        serde_json::json!([{ "id": "readonly", "label": "Open read-only", "checked": false }])
    );
    rt.resolve_file_dialog_choice(Some(FileDialogChoice::new(
        vec![PathBuf::from("/first.txt"), PathBuf::from("/second.txt")],
        None,
        vec!["readonly".into()],
    ))).unwrap();
    rt.frame(6.0 / 60.0);
    assert_eq!(rt.state.answers[5].as_ref().unwrap().as_ref().unwrap().paths, vec![PathBuf::from("/first.txt")]);

    rt.update(|_, tx| {
        tx.show_file_dialog(FileDialogRequest::save(FileDialogOptions::new().checkbox("", "Bad", true)), |s: &mut State, res, _| s.answers.push(res.map_err(|e| e.0)));
    });
    assert!(rt.file_dialog_json().unwrap().get("checkboxes").is_none());
    rt.resolve_file_dialog_choice(Some(FileDialogChoice::new(vec![], Some(0), vec![]))).unwrap();
    rt.frame(7.0 / 60.0);
    assert_eq!(rt.state.answers[6], Ok(None));

    let single_scripted = FileDialogs::scripted_choices([
        (FileDialogKind::Open, false, Some(FileDialogChoice::new(vec![PathBuf::from("/a"), PathBuf::from("/b")], None, vec!["readonly".into()]))),
        (FileDialogKind::Save, false, Some(FileDialogChoice::new(vec![], Some(0), vec![]))),
    ]);
    assert_eq!(
        poll_ready(single_scripted.show(FileDialogRequest::open(noisy))).unwrap().unwrap().paths,
        vec![PathBuf::from("/a")]
    );
    assert_eq!(poll_ready(single_scripted.show(FileDialogRequest::save(FileDialogOptions::new()))).unwrap(), None);
}
