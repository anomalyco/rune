use super::*;
use crate::{
    Cx, Env, Runtime, Tx,
    el::{El, el},
};

#[test]
fn quick_look_validates_syntax_without_touching_filesystem() {
    assert_eq!(
        check_quick_look_path(Path::new("/definitely/missing/preview.pdf")),
        Ok(PathBuf::from("/definitely/missing/preview.pdf")),
    );
    assert_eq!(
        check_quick_look_path(Path::new("relative/image.png")),
        Ok(PathBuf::from("relative/image.png")),
    );
    assert_eq!(
        check_quick_look_path(Path::new("")),
        Err(OpenPathError::Empty)
    );
    assert_eq!(
        check_quick_look_path(Path::new("a\0b")),
        Err(OpenPathError::Invalid)
    );
    assert_eq!(
        check_quick_look_path(Path::new("\0")),
        Err(OpenPathError::Invalid)
    );
}

#[test]
fn tx_quick_look_records_headlessly_cross_platform_and_keeps_path_requests_untouched() {
    fn view(_: &Vec<&'static str>, _: &mut Cx<Vec<&'static str>>) -> El {
        el().size(40.0, 40.0)
            .key("btn")
            .on_press(|s: &mut Vec<&'static str>, tx: &mut Tx| {
                assert_eq!(tx.quick_look_path("/nonexistent/clicked.pdf"), Ok(()));
                s.push("pressed");
            })
    }
    let mut rt = Runtime::new(Vec::new(), view, (40.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let mut results = Vec::new();
    rt.update(|_, tx| {
        results.push(tx.quick_look_path("/nonexistent/first.png"));
        results.push(tx.quick_look_path(""));
        results.push(tx.quick_look_path("bad\0path"));
        results.push(tx.quick_look_path("relative/second.txt"));
        results.push(tx.open_path("/nonexistent/opened.txt"));
    });
    assert_eq!(
        results[..4],
        [
            Ok(()),
            Err(OpenPathError::Empty),
            Err(OpenPathError::Invalid),
            Ok(()),
        ],
    );
    if SUPPORTED_PLATFORM {
        assert_eq!(results[4], Ok(()));
    }

    let btn_at = rt.find("btn").expect("btn");
    rt.pointer_down(btn_at.0, btn_at.1);
    rt.pointer_up(btn_at.0, btn_at.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state, ["pressed"]);
    assert_eq!(
        rt.take_quick_look_requests(),
        [
            PathBuf::from("/nonexistent/first.png"),
            PathBuf::from("relative/second.txt"),
            PathBuf::from("/nonexistent/clicked.pdf"),
        ],
    );
    assert!(rt.take_quick_look_requests().is_empty());
    if SUPPORTED_PLATFORM {
        assert_eq!(
            rt.take_path_requests(),
            [PathRequest {
                path: PathBuf::from("/nonexistent/opened.txt"),
                action: PathAction::Open,
            }],
        );
    }
}

#[test]
fn tx_quick_look_live_host_checks_platform_and_syntax() {
    let mut rt = Runtime::new(
        (),
        |_, _| el().size(20.0, 20.0),
        (20.0, 20.0),
        Env::new(true, 1.0),
    );
    rt.host.open_urls_natively = true;

    let mut empty_res = None;
    let mut nul_res = None;
    let mut valid_res = None;
    rt.update(|_, tx| {
        empty_res = Some(tx.quick_look_path(""));
        nul_res = Some(tx.quick_look_path("bad\0path"));
        if !QUICK_LOOK_SUPPORTED_PLATFORM {
            valid_res = Some(tx.quick_look_path("/nonexistent/preview.pdf"));
        }
    });
    assert_eq!(empty_res, Some(Err(OpenPathError::Empty)));
    assert_eq!(nul_res, Some(Err(OpenPathError::Invalid)));
    if !QUICK_LOOK_SUPPORTED_PLATFORM {
        assert_eq!(valid_res, Some(Err(OpenPathError::Unsupported)));
    }
    assert!(rt.take_quick_look_requests().is_empty());

    // Direct native dispatch seam routes valid paths to the launcher without recording.
    let mut launched = Vec::new();
    let paths = vec![PathBuf::from("/a/one.pdf"), PathBuf::from("/a/two.png")];
    rt.host.dispatch_quick_look_paths(paths.clone(), |path| {
        let fail = path.ends_with("two.png");
        launched.push(path);
        if fail {
            Err(OpenPathError::Failed("simulated".into()))
        } else {
            Ok(())
        }
    });
    assert_eq!(launched, paths);
    assert!(rt.take_quick_look_requests().is_empty());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn offscreen_dialog_suppression_drops_quick_look_requests() {
    let mut rt = Runtime::new(
        (),
        |_, _| el().size(20.0, 20.0),
        (40.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let _guard = crate::compose::suppress_offscreen_dialogs();
    let mut res = None;
    rt.update(|_, tx| {
        res = Some(tx.quick_look_path("/nonexistent/suppressed.pdf"));
    });
    assert_eq!(res, Some(Ok(())));
    assert!(rt.take_quick_look_requests().is_empty());
}

#[test]
fn standalone_quick_look_and_platform_dispatch_seam() {
    // Under `cfg!(test)`, standalone helper runs headless: validates syntax and returns `Ok(())`.
    assert_eq!(crate::quick_look_path(""), Err(OpenPathError::Empty));
    assert_eq!(
        crate::quick_look_path("bad\0path"),
        Err(OpenPathError::Invalid)
    );
    assert_eq!(crate::quick_look_path("/nonexistent/doc.pdf"), Ok(()));

    let mut launched = Vec::new();
    assert_eq!(
        dispatch_quick_look_for_platform(Path::new(""), false, false, |p| {
            launched.push(p);
            Ok(())
        }),
        Err(OpenPathError::Empty),
    );
    assert_eq!(
        dispatch_quick_look_for_platform(Path::new("a\0b"), false, false, |p| {
            launched.push(p);
            Ok(())
        }),
        Err(OpenPathError::Invalid),
    );
    // Live non-macOS returns `Unsupported`; headless returns `Ok(())` without launching.
    assert_eq!(
        dispatch_quick_look_for_platform(Path::new("/a/doc.pdf"), false, false, |p| {
            launched.push(p);
            Ok(())
        }),
        Err(OpenPathError::Unsupported),
    );
    assert_eq!(
        dispatch_quick_look_for_platform(Path::new("/a/doc.pdf"), false, true, |p| {
            launched.push(p);
            Ok(())
        }),
        Ok(()),
    );
    assert_eq!(
        dispatch_quick_look_for_platform(Path::new("/a/doc.pdf"), true, true, |p| {
            launched.push(p);
            Ok(())
        }),
        Ok(()),
    );
    assert!(launched.is_empty());

    // Live macOS invokes the launcher once.
    assert_eq!(
        dispatch_quick_look_for_platform(Path::new("/a/doc.pdf"), true, false, |p| {
            launched.push(p);
            Ok(())
        }),
        Ok(()),
    );
    assert_eq!(launched, [PathBuf::from("/a/doc.pdf")]);

    #[cfg(not(target_os = "macos"))]
    assert_eq!(
        dispatch_quick_look_native(PathBuf::from("/a/doc.pdf")),
        Err(OpenPathError::Unsupported),
    );
}
