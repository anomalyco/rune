fn strip_line_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_str = false;
    let mut escaped = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else if b == b'"' {
            in_str = true;
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn brace_delta(code: &str) -> (bool, usize, usize) {
    let bytes = code.as_bytes();
    let mut in_str = false;
    let mut escaped = false;
    let mut saw_open = false;
    let mut opens = 0usize;
    let mut closes = 0usize;
    for &b in bytes {
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else {
            match b {
                b'"' => in_str = true,
                b'{' => {
                    saw_open = true;
                    opens += 1;
                }
                b'}' => closes += 1,
                _ => {}
            }
        }
    }
    (saw_open, opens, closes)
}

fn assert_symbols_gated(rel_path: &str, needles: &[&str]) {
    let path = format!("{}/{rel_path}", env!("CARGO_MANIFEST_DIR"));
    let src = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {rel_path}: {e}"));
    let mut depth = 0usize;
    let mut pending_gate = false;
    let mut gated_until_depth: Option<usize> = None;
    let mut gated_single_item = false;

    for (idx, raw_line) in src.lines().enumerate() {
        let code = strip_line_comment(raw_line);
        let trimmed = code.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == r#"#[cfg(feature = "apple-private-apis")]"# {
            pending_gate = true;
            continue;
        }
        if trimmed.starts_with("#[") {
            continue;
        }

        let in_gate = gated_until_depth.is_some() || gated_single_item || pending_gate;
        if !in_gate {
            for &needle in needles {
                assert!(
                    !code.contains(needle),
                    "{rel_path}:{}: `{needle}` must be gated behind `apple-private-apis`",
                    idx + 1,
                );
            }
        }

        let (saw_open, opens, closes) = brace_delta(code);
        let depth_before = depth;
        depth = depth + opens - closes;

        if pending_gate {
            pending_gate = false;
            if saw_open {
                if depth > depth_before {
                    gated_until_depth = Some(depth_before);
                }
            } else if !trimmed.ends_with(';') && !trimmed.ends_with(',') {
                gated_single_item = true;
            }
        } else if gated_single_item {
            if saw_open && depth > depth_before {
                gated_until_depth = Some(depth_before);
                gated_single_item = false;
            } else if trimmed.ends_with(';') || trimmed.ends_with(',') {
                gated_single_item = false;
            }
        }

        if let Some(target) = gated_until_depth
            && depth <= target
        {
            gated_until_depth = None;
        }
    }
}

#[test]
fn apple_private_apis_feature_is_opt_in_and_off_by_default() {
    let rune_manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("read crates/rune/Cargo.toml");
    let window_manifest =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../rune-window/Cargo.toml"))
            .expect("read crates/rune-window/Cargo.toml");
    let text_manifest =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../rune-text/Cargo.toml"))
            .expect("read crates/rune-text/Cargo.toml");

    assert!(
        rune_manifest.contains(
            r#"apple-private-apis = ["rune-text/apple-private-apis", "rune-window/apple-private-apis"]"#,
        ),
        "rune must forward apple-private-apis to rune-text and rune-window",
    );
    assert!(
        window_manifest.contains("apple-private-apis = []"),
        "rune-window must define an additive apple-private-apis = [] feature",
    );
    assert!(
        text_manifest.contains("apple-private-apis = []"),
        "rune-text must define an additive apple-private-apis = [] feature",
    );

    for (label, manifest, forbidden) in [
        (
            "rune",
            &rune_manifest,
            &["\"apple-private-apis\"", "\"macos-background-cursor\"", "\"macos-backdrop\""][..],
        ),
        ("rune-window", &window_manifest, &["\"apple-private-apis\""][..]),
        ("rune-text", &text_manifest, &["\"apple-private-apis\""][..]),
    ] {
        let default_line = manifest
            .lines()
            .find(|line| line.trim_start().starts_with("default = ["))
            .unwrap_or_else(|| panic!("{label}/Cargo.toml must declare default features"));
        for &feat in forbidden {
            assert!(
                !default_line.contains(feat),
                "{label}/Cargo.toml default features must not enable {feat}",
            );
        }
    }
}

#[test]
fn apple_private_api_symbols_stay_behind_feature_gate() {
    assert_symbols_gated(
        "../rune-window/src/macos/cursor.rs",
        &[
            "_windowResize",
            "_helpCursor",
            "_zoomInCursor",
            "_zoomOutCursor",
            "busyButClickableCursor",
            "HIServices.framework",
            "performSelector",
        ],
    );
    assert_symbols_gated(
        "../rune-window/src/macos/mod.rs",
        &["CGSMainConnectionID", "CGSSetWindowBackgroundBlurRadius"],
    );
    assert_symbols_gated(
        "../rune-window/src/macos/window.rs",
        &["CGSMainConnectionID", "CGSSetWindowBackgroundBlurRadius"],
    );
    assert_symbols_gated("../rune-window/src/macos/view.rs", &["_wantsKeyDownForEvent"]);
    assert_symbols_gated(
        "../rune-text/src/segmenter/macos.rs",
        &["libicucore", "ubrk_open", "ubrk_setText", "ubrk_next", "ubrk_close"],
    );
}
