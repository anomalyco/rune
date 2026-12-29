fn feature_entries(manifest: &str, name: &str) -> Vec<String> {
    let features = manifest
        .split("[features]\n")
        .nth(1)
        .expect("manifest must define [features]")
        .split("\n[")
        .next()
        .unwrap_or("");
    let prefix = format!("{name} = [");
    let start = features
        .lines()
        .position(|line| line.trim_start().starts_with(&prefix))
        .unwrap_or_else(|| panic!("missing feature `{name}`"));
    let mut joined = String::new();
    for line in features.lines().skip(start) {
        let code = line.split('#').next().unwrap_or(line).trim();
        joined.push_str(code);
        if code.ends_with(']') {
            break;
        }
    }
    let inner = joined
        .strip_prefix(&prefix)
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or_else(|| panic!("unterminated feature `{name}`: {joined}"));
    inner
        .split(',')
        .map(|entry| entry.trim().trim_matches('"').to_string())
        .filter(|entry| !entry.is_empty())
        .collect()
}

fn read_manifest(rel: &str) -> String {
    let path = format!("{}/{rel}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("read {path}: {err}"))
        .replace("\r\n", "\n")
}

#[test]
fn frame_profile_does_not_imply_tooling_or_shader_stack() {
    let forbidden = [
        "tooling",
        "devtools",
        "headless",
        "uber-shaders",
        "dep:rune-preview",
        "json",
    ];
    for rel in [
        "Cargo.toml",
        "../rune-devtools/Cargo.toml",
        "../rune-host/Cargo.toml",
        "../rune-runtime-paint/Cargo.toml",
        "../rune-runtime/Cargo.toml",
        "../rune-el/Cargo.toml",
    ] {
        let entries = feature_entries(&read_manifest(rel), "frame-profile");
        for banned in forbidden {
            assert!(
                !entries.iter().any(|entry| entry == banned),
                "{rel}: `frame-profile` must not imply `{banned}`, got {entries:?}"
            );
        }
    }

    let rune = feature_entries(&read_manifest("Cargo.toml"), "frame-profile");
    assert!(rune.iter().any(|entry| entry == "full-runtime"));
    assert!(
        rune.iter()
            .any(|entry| entry == "rune-devtools?/frame-profile")
    );
    assert!(
        !rune
            .iter()
            .any(|entry| entry == "rune-devtools/frame-profile")
    );

    let host = feature_entries(&read_manifest("../rune-host/Cargo.toml"), "frame-profile");
    assert!(host.iter().any(|entry| entry == "dep:rune-json"));
}

#[test]
fn rune_devtools_is_only_enabled_by_tooling_features() {
    let manifest = read_manifest("Cargo.toml");
    let full_runtime = feature_entries(&manifest, "full-runtime");
    assert!(
        !full_runtime.iter().any(|entry| entry == "dep:rune-devtools"),
        "`full-runtime` must not pull in `dep:rune-devtools`: {full_runtime:?}"
    );

    let devtools = feature_entries(&manifest, "devtools");
    assert!(
        devtools.iter().any(|entry| entry == "dep:rune-devtools"),
        "`devtools` must enable `dep:rune-devtools`: {devtools:?}"
    );

    for feat in ["json", "cpu-boot", "headless", "native-surface", "media", "png", "frame-profile"]
    {
        let entries = feature_entries(&manifest, feat);
        let weak = format!("rune-devtools?/{feat}");
        let strong = format!("rune-devtools/{feat}");
        assert!(
            entries.iter().any(|entry| entry == &weak),
            "`{feat}` must forward weakly via `{weak}`, got {entries:?}"
        );
        assert!(
            !entries.iter().any(|entry| entry == &strong),
            "`{feat}` must not unconditionally enable `{strong}`, got {entries:?}"
        );
    }
}
