use super::*;

#[test]
fn scripted_file_dialogs_tolerate_poisoned_responses_mutex() {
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

    fn scripted_mutex(dialogs: &FileDialogs) -> &Mutex<VecDeque<ScriptedEntry>> {
        match &dialogs.0 {
            Backend::Scripted(m) => m,
            #[cfg(feature = "native-file-dialog")]
            Backend::Native => unreachable!(),
        }
    }

    let open_one = FileDialogs::scripted([ScriptedFileDialog {
        kind: FileDialogKind::Open,
        path: Some(PathBuf::from("alpha.txt")),
    }]);
    let m1 = scripted_mutex(&open_one);
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _g = m1.lock().unwrap();
        panic!("poison open");
    })).is_err());
    assert!(m1.is_poisoned());
    assert_eq!(
        poll_ready(open_one.open(FileDialogOptions::default())),
        Ok(Some(PathBuf::from("alpha.txt")))
    );

    let open_many = FileDialogs::scripted_files([Some(vec![
        PathBuf::from("one.csv"),
        PathBuf::from("two.csv"),
    ])]);
    let m2 = scripted_mutex(&open_many);
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _g = m2.lock().unwrap();
        panic!("poison open_files");
    })).is_err());
    assert!(m2.is_poisoned());
    assert_eq!(
        poll_ready(open_many.open_files(FileDialogOptions::default())),
        Ok(Some(vec![PathBuf::from("one.csv"), PathBuf::from("two.csv")]))
    );

    let open_folders = FileDialogs::scripted_folders([Some(vec![
        PathBuf::from("dir-a"),
        PathBuf::from("dir-b"),
    ])]);
    let mf = scripted_mutex(&open_folders);
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _g = mf.lock().unwrap();
        panic!("poison open_folders");
    })).is_err());
    assert!(mf.is_poisoned());
    assert_eq!(
        poll_ready(open_folders.open_folders(FileDialogOptions::default())),
        Ok(Some(vec![PathBuf::from("dir-a"), PathBuf::from("dir-b")]))
    );

    let pick = FileDialogs::scripted([ScriptedFileDialog {
        kind: FileDialogKind::Open,
        path: Some(PathBuf::from("beta.txt")),
    }]);
    let m3 = scripted_mutex(&pick);
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _g = m3.lock().unwrap();
        panic!("poison show_handles");
    })).is_err());
    assert!(m3.is_poisoned());
    assert!(poll_ready(pick.pick_file(FileDialogOptions::default())).unwrap().is_some());

    let save_choice = SaveFileChoice { path: PathBuf::from("export.dxf"), filter_index: Some(1) };
    let save_dlg = FileDialogs::scripted_saves([Some(save_choice.clone())]);
    let m4 = scripted_mutex(&save_dlg);
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _g = m4.lock().unwrap();
        panic!("poison save_with_filter");
    })).is_err());
    assert!(m4.is_poisoned());
    let save_opts = FileDialogOptions::new().filter("HRT", &["hrt"]).filter("DXF", &["dxf"]);
    assert_eq!(poll_ready(save_dlg.save_with_filter(save_opts)), Ok(Some(save_choice)));
}
