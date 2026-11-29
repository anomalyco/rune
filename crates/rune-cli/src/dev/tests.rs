use super::*;

fn svec(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}

fn hot() -> SelectedMode {
    SelectedMode::Hot { dx_path: PathBuf::from("dx"), windows_opt_in_notice: false }
}

/// What dx 0.7 does with `--args`: splits on whitespace, unquoting nothing.
fn dx_split(arg: &str) -> Vec<String> {
    arg.strip_prefix("--args=").unwrap().split_whitespace().map(str::to_owned).collect()
}

#[test]
fn arguments_dx_can_split_pass_through_hot_mode_as_given() {
    let args = svec(&["--scene", "on", "--name=it's", "\"quoted\"", "a'b\"c", "--path=dir/x,y"]);
    assert_eq!(hot::dx_unsplittable_arg(&args), None);
    for requested in [DevMode::Auto, DevMode::Hot] {
        assert_eq!(fit_app_args(hot(), requested, &args), Ok(hot()));
    }
    assert_eq!(fit_app_args(hot(), DevMode::Hot, &[]), Ok(hot()));
    let joined = format!("--args={}", args.join(" "));
    assert_eq!(dx_split(&joined), args, "dx hands each one to the app unchanged, quotes and all");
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
        assert!(err.message.contains(&format!("{bad:?}")) && err.message.contains("--mode restart"), "{}", err.message);
        match fit_app_args(hot(), DevMode::Auto, &args) {
            Ok(SelectedMode::Restart { reason: Some(reason) }) => assert!(reason.contains("watch-and-restart"), "{reason}"),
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
            assert_eq!(fit_app_args(restart.clone(), requested, &args), Ok(restart.clone()));
        }
    }
}
