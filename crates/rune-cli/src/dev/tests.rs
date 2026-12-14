use super::*;

fn svec(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}

fn hot() -> SelectedMode {
    SelectedMode::Hot {
        dx_path: PathBuf::from("dx"),
        windows_opt_in_notice: false,
    }
}

/// What dx 0.7 does with `--args`: splits on whitespace, unquoting nothing.
fn dx_split(arg: &str) -> Vec<String> {
    arg.strip_prefix("--args=")
        .unwrap()
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

#[test]
fn arguments_dx_can_split_pass_through_hot_mode_as_given() {
    let args = svec(&[
        "--scene",
        "on",
        "--name=it's",
        "\"quoted\"",
        "a'b\"c",
        "--path=dir/x,y",
    ]);
    assert_eq!(hot::dx_unsplittable_arg(&args), None);
    for requested in [DevMode::Auto, DevMode::Hot] {
        assert_eq!(fit_app_args(hot(), requested, &args), Ok(hot()));
    }
    assert_eq!(fit_app_args(hot(), DevMode::Hot, &[]), Ok(hot()));
    let joined = format!("--args={}", args.join(" "));
    assert_eq!(
        dx_split(&joined),
        args,
        "dx hands each one to the app unchanged, quotes and all"
    );
}

#[test]
fn an_argument_with_whitespace_or_none_is_refused_or_restarts() {
    for (args, bad) in [
        (svec(&["--title", "two words"]), "two words"),
        (svec(&["--tab=a\tb"]), "--tab=a\tb"),
        (svec(&["--empty", ""]), ""),
        (svec(&["line\nbreak"]), "line\nbreak"),
    ] {
        assert_eq!(hot::dx_unsplittable_arg(&args), Some(bad));
        let joined = format!("--args={}", args.join(" "));
        assert_ne!(dx_split(&joined), args, "dx would corrupt {bad:?}");
        let err = fit_app_args(hot(), DevMode::Hot, &args).unwrap_err();
        assert!(
            err.message.contains(&format!("{bad:?}")) && err.message.contains("--mode restart"),
            "{}",
            err.message
        );
        match fit_app_args(hot(), DevMode::Auto, &args) {
            Ok(SelectedMode::Restart {
                reason: Some(reason),
            }) => assert!(reason.contains("watch-and-restart"), "{reason}"),
            other => panic!("auto mode with {bad:?}: {other:?}"),
        }
    }
}

#[test]
fn restart_mode_takes_any_argument() {
    let args = svec(&["two words", ""]);
    for reason in [None, Some("no dx".to_string())] {
        let restart = SelectedMode::Restart { reason };
        for requested in [DevMode::Auto, DevMode::Restart] {
            assert_eq!(
                fit_app_args(restart.clone(), requested, &args),
                Ok(restart.clone())
            );
        }
    }
}

#[test]
fn cdylib_mode_requires_explicit_opt_in_and_preserves_dual_target_auto_compat() {
    let ready = DxStatus::Ready {
        path: PathBuf::from("/usr/local/bin/dx"),
        version: "dioxus 0.7.10".to_string(),
    };

    // Merely having `[lib] crate-type = ["cdylib"]` WITHOUT opt-in must NOT hijack DevMode::Auto
    // (preserves dual-target examples like `examples/kit-gallery`).
    assert_eq!(
        select_mode_with_cdylib(DevMode::Auto, false, true, Some("kit_gallery"), false, &ready)
            .unwrap(),
        SelectedMode::Hot {
            dx_path: PathBuf::from("/usr/local/bin/dx"),
            windows_opt_in_notice: false,
        }
    );
    assert!(matches!(
        select_mode_with_cdylib(DevMode::Auto, true, true, Some("kit_gallery"), false, &ready)
            .unwrap(),
        SelectedMode::Restart { reason: Some(_) }
    ));

    // Explicit `[package.metadata.rune] hot = "cdylib"` opt-in selects Cdylib in Auto on Windows,
    // macOS, and Linux even when dx is missing.
    for is_windows in [true, false] {
        for has_hot in [true, false] {
            for dx in [&DxStatus::Missing, &ready] {
                assert_eq!(
                    select_mode_with_cdylib(
                        DevMode::Auto,
                        is_windows,
                        has_hot,
                        Some("my_views"),
                        true,
                        dx,
                    )
                    .unwrap(),
                    SelectedMode::Cdylib {
                        lib_name: "my_views".to_string(),
                    }
                );
            }
        }
    }

    // Explicit --cdylib / --mode cdylib succeeds whenever a cdylib target exists (even without
    // metadata opt-in) and errors clearly when no cdylib target is configured.
    assert_eq!(
        select_mode_with_cdylib(
            DevMode::Cdylib,
            true,
            false,
            Some("my_views"),
            false,
            &DxStatus::Missing,
        )
        .unwrap(),
        SelectedMode::Cdylib {
            lib_name: "my_views".to_string(),
        }
    );
    let err =
        select_mode_with_cdylib(DevMode::Cdylib, false, true, None, true, &ready).unwrap_err();
    assert!(err.message.contains("cdylib"), "{}", err.message);
}

#[test]
fn cdylib_mode_preserves_arbitrary_app_args_and_cli_flags_parse() {
    let cdylib = SelectedMode::Cdylib {
        lib_name: "my_views".to_string(),
    };
    let args = svec(&["--title", "two words", ""]);
    for requested in [DevMode::Auto, DevMode::Cdylib] {
        assert_eq!(
            fit_app_args(cdylib.clone(), requested, &args),
            Ok(cdylib.clone())
        );
    }

    let parsed_flag = crate::args::parse(&svec(&["rune", "dev", "--cdylib"])).unwrap();
    match parsed_flag {
        crate::args::Command::Dev(dev) => assert_eq!(dev.mode, Some(DevMode::Cdylib)),
        other => panic!("expected Dev, got {other:?}"),
    }

    let parsed_mode = crate::args::parse(&svec(&["rune", "dev", "--mode", "cdylib"])).unwrap();
    match parsed_mode {
        crate::args::Command::Dev(dev) => assert_eq!(dev.mode, Some(DevMode::Cdylib)),
        other => panic!("expected Dev, got {other:?}"),
    }

    assert!(crate::args::parse(&svec(&["rune", "dev", "--cdylib=true"])).is_err());
}