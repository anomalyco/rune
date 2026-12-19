use std::path::PathBuf;

use super::*;
use crate::{Cx, El, Env, Runtime, StateAccess, Tx, el};

#[derive(Default)]
struct State {
    single: Vec<Result<Option<PathBuf>, String>>,
    many: Vec<Result<Option<Vec<PathBuf>>, String>>,
    saved: Vec<Result<Option<SaveFileChoice>, String>>,
    choices: Vec<Result<Option<FileDialogChoice>, String>>,
    handle: Vec<Result<Option<String>, String>>,
    handles: Vec<Result<Option<Vec<String>>, String>>,
    photos: Vec<Result<Option<Vec<String>>, String>>,
    wrong_cast_none: usize,
}

struct DroppedStage;

fn empty_view(_: &State, _: &mut Cx<State>) -> El {
    el().size(40.0, 20.0)
}

fn new_rt() -> Runtime<State> {
    let mut rt = Runtime::new(State::default(), empty_view, (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

/// Non-generic helper proving erased file-dialog methods compile without naming `S`.
fn ask_open_non_generic(tx: &mut Tx, opts: FileDialogOptions) {
    tx.open_file_erased(opts, |mut s: StateAccess<'_>, res, _| {
        let missed = s.reborrow().cast::<DroppedStage>().is_none();
        if let Some(st) = s.cast::<State>() {
            if missed {
                st.wrong_cast_none += 1;
            }
            st.single.push(res.map_err(|e| e.0));
        }
    });
}

#[test]
fn file_dialog_erased_methods_deliver_answers_via_state_access() {
    let mut rt = new_rt();

    // open_file_erased (through a non-generic helper)
    rt.update(|_, tx| ask_open_non_generic(tx, FileDialogOptions::new()));
    rt.resolve_file_dialog(Some(PathBuf::from("/fixture/open.txt"))).unwrap();
    rt.frame(1.0 / 60.0);

    // open_files_erased
    rt.update(|_, tx| {
        tx.open_files_erased(FileDialogOptions::new(), |s, res, _| {
            s.downcast::<State>().many.push(res.map_err(|e| e.0));
        });
    });
    rt.resolve_file_dialog_files(Some(vec![
        PathBuf::from("/fixture/a.txt"),
        PathBuf::from("/fixture/b.txt"),
    ]))
    .unwrap();
    rt.frame(1.0 / 60.0);

    // save_file_erased
    rt.update(|_, tx| {
        tx.save_file_erased(FileDialogOptions::new(), |s, res, _| {
            s.downcast::<State>().single.push(res.map_err(|e| e.0));
        });
    });
    rt.resolve_file_dialog(Some(PathBuf::from("/fixture/save.txt"))).unwrap();
    rt.frame(1.0 / 60.0);

    // save_file_with_filter_erased
    rt.update(|_, tx| {
        let opts = FileDialogOptions::new()
            .filter("Text", &["txt"])
            .filter("JSON", &["json"]);
        tx.save_file_with_filter_erased(opts, |s, res, _| {
            s.downcast::<State>().saved.push(res.map_err(|e| e.0));
        });
    });
    rt.resolve_save_file_dialog(Some(SaveFileChoice {
        path: PathBuf::from("/fixture/out.json"),
        filter_index: Some(1),
    }))
    .unwrap();
    rt.frame(1.0 / 60.0);

    // show_file_dialog_erased (with checkbox)
    rt.update(|_, tx| {
        let req = FileDialogRequest::save(FileDialogOptions::new().filter("CSV", &["csv"]))
            .checkbox("headers", "Include headers", true);
        tx.show_file_dialog_erased(req, |s, res, _| {
            s.downcast::<State>().choices.push(res.map_err(|e| e.0));
        });
    });
    rt.resolve_file_dialog_choice(Some(FileDialogChoice::new(
        vec![PathBuf::from("/fixture/export.csv")],
        Some(0),
        vec!["headers".into()],
    )))
    .unwrap();
    rt.frame(1.0 / 60.0);

    // open_folder_erased
    rt.update(|_, tx| {
        tx.open_folder_erased(FileDialogOptions::new(), |s, res, _| {
            s.downcast::<State>().single.push(res.map_err(|e| e.0));
        });
    });
    rt.resolve_file_dialog(Some(PathBuf::from("/fixture/dir"))).unwrap();
    rt.frame(1.0 / 60.0);

    // open_folders_erased (cancelled)
    rt.update(|_, tx| {
        tx.open_folders_erased(FileDialogOptions::new(), |s, res, _| {
            s.downcast::<State>().many.push(res.map_err(|e| e.0));
        });
    });
    rt.resolve_file_dialog_files(None).unwrap();
    rt.frame(1.0 / 60.0);

    // pick_file_erased
    rt.update(|_, tx| {
        tx.pick_file_erased(FileDialogOptions::new(), |s, res, _| {
            let mapped = res.map(|opt| opt.map(|h| h.name().to_owned())).map_err(|e| e.0);
            s.downcast::<State>().handle.push(mapped);
        });
    });
    rt.resolve_file_dialog_handle(Some(FileHandle::from_bytes("one.bin", b"1".to_vec()))).unwrap();
    rt.frame(1.0 / 60.0);

    // pick_files_erased
    rt.update(|_, tx| {
        tx.pick_files_erased(FileDialogOptions::new(), |s, res, _| {
            let mapped = res
                .map(|opt| opt.map(|list| list.into_iter().map(|h| h.name().to_owned()).collect()))
                .map_err(|e| e.0);
            s.downcast::<State>().handles.push(mapped);
        });
    });
    rt.resolve_file_dialog_handles(Some(vec![
        FileHandle::from_bytes("x.bin", b"x".to_vec()),
        FileHandle::from_bytes("y.bin", b"y".to_vec()),
    ]))
    .unwrap();
    rt.frame(1.0 / 60.0);

    // pick_save_file_erased (cancelled)
    rt.update(|_, tx| {
        tx.pick_save_file_erased(FileDialogOptions::new(), |s, res, _| {
            let mapped = res.map(|opt| opt.map(|h| h.name().to_owned())).map_err(|e| e.0);
            s.downcast::<State>().handle.push(mapped);
        });
    });
    rt.resolve_file_dialog_handle(None).unwrap();
    rt.frame(1.0 / 60.0);

    // pick_photos_erased
    rt.update(|_, tx| {
        tx.pick_photos_erased(PhotoPickerOptions::default(), |s, res, _| {
            let mapped = res
                .map(|opt| opt.map(|list| list.into_iter().map(|h| h.name().to_owned()).collect()))
                .map_err(|e| e.to_string());
            s.downcast::<State>().photos.push(mapped);
        });
    });
    rt.resolve_file_dialog_handles(Some(vec![FileHandle::from_bytes(
        "shot.jpg",
        b"jpg".to_vec(),
    )]))
    .unwrap();
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.wrong_cast_none, 1);
    assert_eq!(
        rt.state.single,
        vec![
            Ok(Some(PathBuf::from("/fixture/open.txt"))),
            Ok(Some(PathBuf::from("/fixture/save.txt"))),
            Ok(Some(PathBuf::from("/fixture/dir"))),
        ]
    );
    assert_eq!(
        rt.state.many,
        vec![
            Ok(Some(vec![PathBuf::from("/fixture/a.txt"), PathBuf::from("/fixture/b.txt")])),
            Ok(None),
        ]
    );
    assert_eq!(
        rt.state.saved,
        vec![Ok(Some(SaveFileChoice {
            path: PathBuf::from("/fixture/out.json"),
            filter_index: Some(1),
        }))]
    );
    let choice = rt.state.choices[0].as_ref().unwrap().as_ref().unwrap();
    assert_eq!(choice.paths, vec![PathBuf::from("/fixture/export.csv")]);
    assert_eq!(choice.filter_index, Some(0));
    assert!(choice.is_checked("headers"));
    assert_eq!(rt.state.handle, vec![Ok(Some("one.bin".into())), Ok(None)]);
    assert_eq!(rt.state.handles, vec![Ok(Some(vec!["x.bin".into(), "y.bin".into()]))]);
    assert_eq!(rt.state.photos, vec![Ok(Some(vec!["shot.jpg".into()]))]);
}
