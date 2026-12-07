use super::{
    AttemptError, BUILTIN_MIN_MSL, METAL2_MAX_MSL, compile_with_fallback, decode_msl_version,
    encode_msl_version, fallback_sequence, is_version_rejection, normalize_ios_major,
    parse_os_major, select_msl_version,
};

#[test]
fn metal3_devices_keep_full_os_msl_version() {
    assert_eq!(select_msl_version(27, true), (4, 0));
    assert_eq!(select_msl_version(26, true), (4, 0));
    assert_eq!(select_msl_version(16, true), (3, 2));
    assert_eq!(select_msl_version(15, true), (3, 2));
    assert_eq!(select_msl_version(14, true), (3, 1));
    assert_eq!(select_msl_version(13, true), (3, 0));
    assert_eq!(select_msl_version(12, true), (2, 4));
    assert_eq!(select_msl_version(11, true), (2, 3));
    assert_eq!(select_msl_version(10, true), (2, 3));
    assert_eq!(select_msl_version(0, true), (3, 0));
}

#[test]
fn metal2_devices_cap_initial_msl_at_3_1() {
    assert_eq!(METAL2_MAX_MSL, (3, 1));
    assert_eq!(BUILTIN_MIN_MSL, (3, 0));
    assert_eq!(select_msl_version(27, false), (3, 1));
    assert_eq!(select_msl_version(26, false), (3, 1));
    assert_eq!(select_msl_version(16, false), (3, 1));
    assert_eq!(select_msl_version(15, false), (3, 1));
    assert_eq!(select_msl_version(14, false), (3, 1));
    assert_eq!(select_msl_version(13, false), (3, 0));
    assert_eq!(select_msl_version(12, false), (2, 4));
    assert_eq!(select_msl_version(11, false), (2, 3));
    assert_eq!(select_msl_version(0, false), (3, 0));
}

#[test]
fn os_version_parsing_and_ios_mapping() {
    assert_eq!(parse_os_major("15.8.3"), 15);
    assert_eq!(parse_os_major("26.0"), 26);
    assert_eq!(parse_os_major(" 14.7.1\n"), 14);
    assert_eq!(parse_os_major("13"), 13);
    assert_eq!(parse_os_major(""), 0);
    assert_eq!(parse_os_major("unknown"), 0);

    assert_eq!(normalize_ios_major(26), 26);
    assert_eq!(normalize_ios_major(27), 27);
    assert_eq!(normalize_ios_major(19), 15);
    assert_eq!(normalize_ios_major(18), 15);
    assert_eq!(normalize_ios_major(17), 14);
    assert_eq!(normalize_ios_major(16), 13);
    assert_eq!(normalize_ios_major(15), 12);
    assert_eq!(normalize_ios_major(14), 11);
    assert_eq!(normalize_ios_major(0), 0);
}

#[test]
fn encoding_roundtrips_and_preserves_order() {
    let ladder = [(4, 0), (3, 2), (3, 1), (3, 0), (2, 4), (2, 3)];
    for &version in &ladder {
        assert_eq!(decode_msl_version(encode_msl_version(version)), version);
    }
    for pair in ladder.windows(2) {
        assert!(encode_msl_version(pair[0]) > encode_msl_version(pair[1]));
    }
}

#[test]
fn fallback_sequence_steps_down_to_2_3() {
    let collect = |start| fallback_sequence(start).collect::<Vec<_>>();
    assert_eq!(collect((4, 0)), vec![(4, 0), (3, 2), (3, 1), (3, 0), (2, 4), (2, 3)]);
    assert_eq!(collect((3, 2)), vec![(3, 2), (3, 1), (3, 0), (2, 4), (2, 3)]);
    assert_eq!(collect((3, 1)), vec![(3, 1), (3, 0), (2, 4), (2, 3)]);
    assert_eq!(collect((3, 0)), vec![(3, 0), (2, 4), (2, 3)]);
    assert_eq!(collect((2, 4)), vec![(2, 4), (2, 3)]);
    assert_eq!(collect((2, 3)), vec![(2, 3)]);
    assert_eq!(collect((3, 3)), vec![(3, 3), (3, 2), (3, 1), (3, 0), (2, 4), (2, 3)]);
    assert_eq!(collect((2, 2)), vec![(2, 2)]);
}

#[test]
fn version_rejection_detection_matches_compiler_errors_only() {
    assert!(is_version_rejection("error: invalid value 'metal3.2' in '-std=metal3.2'"));
    assert!(is_version_rejection("error: invalid value 'metal4.0' in '-std=metal4.0'"));
    assert!(is_version_rejection("ERROR: Invalid Value 'macos-metal2.4' in '-STD=macos-metal2.4'"));
    assert!(is_version_rejection("Compiler failed to build request"));
    assert!(is_version_rejection("compiler failed to build request"));
    assert!(is_version_rejection("unsupported language version 3.2"));
    assert!(is_version_rejection("invalid language version specified"));
    assert!(is_version_rejection("Requested language version is not supported on this GPU"));

    assert!(!is_version_rejection("program_source:12:5: error: use of undeclared identifier 'foo'"));
    assert!(!is_version_rejection("Compiler failed with XPC_ERROR_CONNECTION_INVALID"));
    assert!(!is_version_rejection("invalid value in buffer offset"));
    assert!(!is_version_rejection(""));
}

#[test]
fn compile_with_fallback_succeeds_without_retries_when_accepted() {
    let mut tried = Vec::new();
    let result = compile_with_fallback((3, 2), |lang| {
        tried.push(lang);
        Ok::<_, AttemptError>("lib")
    });
    assert_eq!(result, Ok(("lib", (3, 2))));
    assert_eq!(tried, vec![(3, 2)]);
}

#[test]
fn compile_with_fallback_downgrades_on_std_rejection_and_build_request_failure() {
    let mut tried = Vec::new();
    let result = compile_with_fallback((3, 2), |lang| {
        tried.push(lang);
        match lang {
            (3, 2) => Err(AttemptError::Compile {
                raw: "error: invalid value 'metal3.2' in '-std=metal3.2'".into(),
                formatted: "vs: Metal: error: invalid value 'metal3.2' in '-std=metal3.2'".into(),
            }),
            (3, 1) => Err(AttemptError::Compile {
                raw: "Compiler failed to build request".into(),
                formatted: "vs: Metal: Compiler failed to build request".into(),
            }),
            (3, 0) => Ok("ok-3.0"),
            _ => unreachable!(),
        }
    });
    assert_eq!(result, Ok(("ok-3.0", (3, 0))));
    assert_eq!(tried, vec![(3, 2), (3, 1), (3, 0)]);
}

#[test]
fn compile_with_fallback_stops_immediately_on_non_version_error() {
    let mut tried = Vec::new();
    let result = compile_with_fallback((3, 2), |lang| {
        tried.push(lang);
        Err::<(), _>(AttemptError::Compile {
            raw: "program_source:4:1: error: expected ';'".into(),
            formatted: "vs: Metal: program_source:4:1: error: expected ';'".into(),
        })
    });
    assert_eq!(result, Err("vs: Metal: program_source:4:1: error: expected ';'".into()));
    assert_eq!(tried, vec![(3, 2)]);
}

#[test]
fn compile_with_fallback_preserves_translate_error_or_initial_rejection() {
    let mut tried = Vec::new();
    let initial = compile_with_fallback((3, 2), |lang| {
        tried.push(lang);
        Err::<(), _>(AttemptError::Translate("vs: MSL: Unsupported".into()))
    });
    assert_eq!(initial, Err("vs: MSL: Unsupported".into()));
    assert_eq!(tried, vec![(3, 2)]);

    let mut tried_after = Vec::new();
    let after_rejection = compile_with_fallback::<()>((3, 1), |lang| {
        tried_after.push(lang);
        match lang {
            (3, 1) => Err(AttemptError::Compile {
                raw: "error: invalid value 'metal3.1' in '-std=metal3.1'".into(),
                formatted: "vs: Metal: invalid 3.1".into(),
            }),
            (3, 0) => Err(AttemptError::Compile {
                raw: "Compiler failed to build request".into(),
                formatted: "vs: Metal: failed 3.0".into(),
            }),
            (2, 4) => Err(AttemptError::Translate("vs: MSL: needs 3.0".into())),
            _ => unreachable!(),
        }
    });
    assert_eq!(after_rejection, Err("vs: Metal: invalid 3.1 (also rejected MSL 3.0)".into()));
    assert_eq!(tried_after, vec![(3, 1), (3, 0), (2, 4)]);
}

#[test]
fn compile_with_fallback_reports_non_version_error_after_downgrade() {
    let result = compile_with_fallback::<()>((3, 2), |lang| match lang {
        (3, 2) => Err(AttemptError::Compile {
            raw: "error: invalid value 'metal3.2' in '-std=metal3.2'".into(),
            formatted: "vs: Metal: rejected 3.2".into(),
        }),
        (3, 1) => Err(AttemptError::Compile {
            raw: "use of undeclared identifier 'x'".into(),
            formatted: "vs: Metal: use of undeclared identifier 'x'".into(),
        }),
        _ => unreachable!(),
    });
    assert_eq!(
        result,
        Err("vs: Metal: use of undeclared identifier 'x' (after downgrading from MSL 3.2 to 3.1; initial error: vs: Metal: rejected 3.2)".into())
    );
}

#[test]
fn compile_with_fallback_annotates_exhausted_ladder() {
    let result = compile_with_fallback((3, 1), |lang| {
        Err::<(), _>(AttemptError::Compile {
            raw: "Compiler failed to build request".into(),
            formatted: format!("vs: Metal: rejected {}.{}", lang.0, lang.1),
        })
    });
    assert_eq!(
        result,
        Err("vs: Metal: rejected 3.1 (also rejected MSL 3.0, 2.4, 2.3)".into())
    );

    let floor = compile_with_fallback((2, 3), |_| {
        Err::<(), _>(AttemptError::Compile {
            raw: "Compiler failed to build request".into(),
            formatted: "vs: Metal: rejected 2.3".into(),
        })
    });
    assert_eq!(floor, Err("vs: Metal: rejected 2.3".into()));
}
