use std::thread;

use super::has_explicit_linker_in_cargo_config;

fn config_with_target(spec: &str) -> String {
    format!("[target.{spec:?}]\nlinker = \"lld\"\n")
}

fn nested_cfg(op: &str, depth: usize, leaf: &str) -> String {
    let mut cfg = String::with_capacity(32 + depth * (op.len() + 2) + leaf.len());
    cfg.push_str("[target.'cfg(");
    for _ in 0..depth {
        cfg.push_str(op);
        cfg.push('(');
    }
    cfg.push_str(leaf);
    for _ in 0..depth {
        cfg.push(')');
    }
    cfg.push_str(")']\nlinker = \"lld\"\n");
    cfg
}

#[test]
fn deeply_nested_cfg_expr_does_not_overflow_stack() {
    let handle = thread::Builder::new()
        .name("deep-cfg-expr".into())
        .stack_size(1024 * 1024)
        .spawn(|| {
            let depth = 50_000;

            let all_unix = nested_cfg("all", depth, "unix");
            assert!(has_explicit_linker_in_cargo_config(
                &all_unix,
                "x86_64-unknown-linux-gnu"
            ));
            assert!(!has_explicit_linker_in_cargo_config(
                &all_unix,
                "x86_64-pc-windows-msvc"
            ));

            let any_macos = nested_cfg("any", depth, r#"target_os = "macos""#);
            assert!(has_explicit_linker_in_cargo_config(
                &any_macos,
                "aarch64-apple-darwin"
            ));
            assert!(!has_explicit_linker_in_cargo_config(
                &any_macos,
                "x86_64-unknown-linux-gnu"
            ));

            let not_even = nested_cfg("not", depth, "unix");
            assert!(has_explicit_linker_in_cargo_config(
                &not_even,
                "x86_64-unknown-linux-gnu"
            ));
            assert!(!has_explicit_linker_in_cargo_config(
                &not_even,
                "x86_64-pc-windows-msvc"
            ));

            let not_odd = nested_cfg("not", depth + 1, "unix");
            assert!(!has_explicit_linker_in_cargo_config(
                &not_odd,
                "x86_64-unknown-linux-gnu"
            ));
            assert!(has_explicit_linker_in_cargo_config(
                &not_odd,
                "x86_64-pc-windows-msvc"
            ));

            let empty_all = nested_cfg("all", depth, "");
            assert!(has_explicit_linker_in_cargo_config(
                &empty_all,
                "x86_64-unknown-linux-gnu"
            ));

            let empty_any = nested_cfg("any", depth, "");
            assert!(!has_explicit_linker_in_cargo_config(
                &empty_any,
                "x86_64-unknown-linux-gnu"
            ));
        })
        .expect("spawn bounded-stack test thread");

    handle.join().expect("deep cfg evaluation should not panic");
}

#[test]
fn cfg_expr_validates_balanced_parens_and_syntax() {
    let invalid_specs = [
        // Sibling clauses without an outer combinator (closing paren does not match the opening one).
        "cfg(all(windows), all(windows))",
        "cfg(all(unix), all(windows))",
        "cfg(any(windows), any(windows))",
        "cfg(not(windows), not(windows))",
        "cfg(not(unix), all(unix))",
        "cfg(unix, windows)",
        "cfg(unix,)",
        // Trailing tokens or extra/missing parentheses.
        "cfg(unix) extra )",
        "cfg(unix))",
        "cfg(all(unix)",
        "cfg(all(unix)))",
        // Invalid arity or empty/malformed forms.
        "cfg()",
        "cfg(not())",
        "cfg(not(unix, windows))",
        "cfg(not(unix,))",
        "cfg(all(, unix))",
        "cfg(all(unix, , windows))",
        "cfg(unknown_op(unix))",
        r#"cfg(target_os = "linux""#,
        r#"cfg(target_os = "linux)"#,
        "cfg(target_os = linux)",
    ];

    for spec in invalid_specs {
        let cfg = config_with_target(spec);
        for triple in [
            "x86_64-unknown-linux-gnu",
            "aarch64-apple-darwin",
            "x86_64-pc-windows-msvc",
        ] {
            assert!(
                !has_explicit_linker_in_cargo_config(&cfg, triple),
                "malformed spec {spec:?} should not match {triple}"
            );
        }
    }
}

#[test]
fn cfg_expr_preserves_valid_combinators_and_predicates() {
    let all_empty = config_with_target("cfg(all())");
    assert!(has_explicit_linker_in_cargo_config(
        &all_empty,
        "aarch64-apple-darwin"
    ));

    let any_empty = config_with_target("cfg(any())");
    assert!(!has_explicit_linker_in_cargo_config(
        &any_empty,
        "aarch64-apple-darwin"
    ));

    let linux_x64_trailing = config_with_target(r#"cfg(all(unix, target_arch = "x86_64",))"#);
    assert!(has_explicit_linker_in_cargo_config(
        &linux_x64_trailing,
        "x86_64-unknown-linux-gnu"
    ));
    assert!(!has_explicit_linker_in_cargo_config(
        &linux_x64_trailing,
        "aarch64-unknown-linux-gnu"
    ));
    assert!(!has_explicit_linker_in_cargo_config(
        &linux_x64_trailing,
        "x86_64-pc-windows-msvc"
    ));

    let unix_non_musl =
        config_with_target(r#"cfg(all(target_family = "unix", not(target_env = "musl")))"#);
    assert!(has_explicit_linker_in_cargo_config(
        &unix_non_musl,
        "x86_64-unknown-linux-gnu"
    ));
    assert!(!has_explicit_linker_in_cargo_config(
        &unix_non_musl,
        "x86_64-unknown-linux-musl"
    ));
    assert!(!has_explicit_linker_in_cargo_config(
        &unix_non_musl,
        "x86_64-pc-windows-msvc"
    ));

    let spaced = config_with_target(
        r#"cfg ( any ( all ( target_os = "linux" , target_env = "gnu" ) , target_os = "macos" , ) )"#,
    );
    assert!(has_explicit_linker_in_cargo_config(
        &spaced,
        "x86_64-unknown-linux-gnu"
    ));
    assert!(has_explicit_linker_in_cargo_config(
        &spaced,
        "aarch64-apple-darwin"
    ));
    assert!(!has_explicit_linker_in_cargo_config(
        &spaced,
        "x86_64-unknown-linux-musl"
    ));

    // Unknown predicate keys remain conservatively true, including strings containing parens/commas/quotes.
    let quoted_specials =
        config_with_target(r#"cfg(all(target_os = "linux", custom = "a,b)c\"d"))"#);
    assert!(has_explicit_linker_in_cargo_config(
        &quoted_specials,
        "x86_64-unknown-linux-gnu"
    ));
    assert!(!has_explicit_linker_in_cargo_config(
        &quoted_specials,
        "x86_64-pc-windows-msvc"
    ));

    // Exact triple and empty active_triple defaults continue to match.
    let exact = config_with_target("x86_64-unknown-linux-gnu");
    assert!(has_explicit_linker_in_cargo_config(
        &exact,
        "x86_64-unknown-linux-gnu"
    ));
    assert!(!has_explicit_linker_in_cargo_config(
        &exact,
        "aarch64-apple-darwin"
    ));
    assert!(has_explicit_linker_in_cargo_config(&exact, ""));
}
