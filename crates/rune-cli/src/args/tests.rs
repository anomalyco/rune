use super::{Command, parse, split_flag, value_or_next};

fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn value_or_next_rejects_following_flags_and_separator() {
    for argv in [
        &["--out"][..],
        &["--out", "--"][..],
        &["--out", "--scene", "on"][..],
        &["--out", "--scene=on"][..],
        &["--out", "-h"][..],
        &["--out", "-p"][..],
    ] {
        let args = svec(argv);
        let mut i = 0;
        let (flag, inline) = split_flag(&args[0]);
        let Err(err) = value_or_next(&args, &mut i, flag, inline) else {
            panic!("expected error for {argv:?}");
        };
        assert!(err.to_string().contains("--out requires a value"), "{argv:?}: {err}");
    }

    for (argv, expected) in [
        (&["rune", "dev", "--package", "--mode", "hot"][..], "--package requires a value"),
        (&["rune", "dev", "--package", "--", "--scene", "on"][..], "--package requires a value"),
        (&["rune", "dev", "-p", "-F", "foo"][..], "--package requires a value"),
        (&["rune", "dev", "--package", "-h"][..], "--package requires a value"),
    ] {
        let Err(err) = parse(&svec(argv)) else {
            panic!("expected error for {argv:?}");
        };
        assert!(err.to_string().contains(expected), "{argv:?}: {err}");
    }
}

#[test]
fn value_or_next_keeps_inline_dash_and_negative_values() {
    for (argv, expected) in [
        (&["--file", "-"][..], "-"),
        (&["--rect", "-10,-5,100,50"][..], "-10,-5,100,50"),
        (&["--offset", "-0.5"][..], "-0.5"),
        (&["--out", "-leading.runecap"][..], "-leading.runecap"),
        (&["--out=--scene"][..], "--scene"),
        (&["--out=--"][..], "--"),
        (&["--out=-h"][..], "-h"),
    ] {
        let args = svec(argv);
        let mut i = 0;
        let (flag, inline) = split_flag(&args[0]);
        let got = value_or_next(&args, &mut i, flag, inline)
            .unwrap_or_else(|e| panic!("expected value for {argv:?}: {e}"));
        assert_eq!(got, expected, "{argv:?}");
    }

    match parse(&svec(&["rune", "dev", "--package=--weird"])) {
        Ok(Command::Dev(dev)) => assert_eq!(dev.package.as_deref(), Some("--weird")),
        other => panic!("expected Dev with inline package, got {other:?}"),
    }
}
