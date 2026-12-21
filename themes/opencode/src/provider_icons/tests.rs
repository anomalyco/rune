use rune_json::Value;

use super::{
    DynamicProviderIcons, FALLBACK, NAMES, has_registered_pack, named, register_into, register_provider_icons_json,
};
use crate::pack::{
    MAX_ALIAS_DEPTH, MAX_BODY_BYTES, MAX_DYNAMIC_ICONS, MAX_LEAKED_BYTES, MAX_NAME_BYTES, MAX_PACK_JSON_BYTES,
    MAX_VIEW_BOX, validate_svg_body,
};

#[test]
fn core_providers_are_always_inline() {
    let core = [
        "amazon-bedrock",
        "anthropic",
        "azure",
        "claude-agent",
        "deepseek",
        "github-copilot",
        "google",
        "groq",
        "mistral",
        "ollama-cloud",
        "openai",
        "opencode",
        "opencode-go",
        "openrouter",
        "synthetic",
        "xai",
    ];
    for id in core {
        let icon = named(id).unwrap_or_else(|| panic!("core provider {id} missing"));
        assert_eq!(icon.name, id);
        assert!(icon.view > 0.0 && icon.view <= MAX_VIEW_BOX);
        validate_svg_body(icon.name, icon.body).unwrap_or_else(|e| panic!("core provider {id}: {e}"));
    }
    assert_eq!(FALLBACK.name, "synthetic");
}

#[test]
fn register_provider_icons_json_supports_definitions_and_alias_chains() {
    let pack = r#"{
        "test-w3r5-chain-top": "test-w3r5-chain-mid",
        "test-w3r5-chain-mid": "synthetic",
        "test-w3r5-gamma": "test-w3r5-beta",
        "test-w3r5-beta": "test-w3r5-alpha",
        "test-w3r5-alpha": { "view": 24.0, "body": "<path d=\"M2 2h20v20H2Z\" fill=\"currentColor\"/>" }
    }"#;
    let added = register_provider_icons_json(pack).expect("valid pack with alias chains registers");
    assert_eq!(added, 5);
    assert!(has_registered_pack());

    let alpha = named("test-w3r5-alpha").expect("alpha registered");
    let beta = named("test-w3r5-beta").expect("beta alias registered");
    let gamma = named("test-w3r5-gamma").expect("gamma chained alias registered");
    let chain_top = named("test-w3r5-chain-top").expect("inline chained alias registered");
    let chain_mid = named("test-w3r5-chain-mid").expect("inline mid alias registered");

    assert_eq!(alpha.name, "test-w3r5-alpha");
    assert_eq!(alpha.view, 24.0);
    assert_eq!(beta.name, "test-w3r5-beta");
    assert_eq!(gamma.name, "test-w3r5-gamma");
    assert!(std::ptr::eq(beta.body.as_ptr(), alpha.body.as_ptr()));
    assert!(std::ptr::eq(gamma.body.as_ptr(), alpha.body.as_ptr()));
    assert!(std::ptr::eq(chain_mid.body.as_ptr(), FALLBACK.body.as_ptr()));
    assert!(std::ptr::eq(chain_top.body.as_ptr(), FALLBACK.body.as_ptr()));

    // Idempotent re-registration does not leak or change pointers.
    assert_eq!(register_provider_icons_json(pack).expect("idempotent"), 0);
    assert!(std::ptr::eq(named("test-w3r5-alpha").unwrap(), alpha));
    assert!(std::ptr::eq(named("test-w3r5-gamma").unwrap(), gamma));
}

#[test]
fn register_provider_icons_json_rejects_cycles_invalid_svg_and_malformed_packs_atomically() {
    assert!(register_provider_icons_json("not json").is_err());
    assert!(register_provider_icons_json("[]").is_err());
    assert!(register_provider_icons_json(r#"{"": {"view": 24, "body": "<path d=\"M0 0h1\"/>"}}"#).is_err());
    assert!(register_provider_icons_json(r#"{"test-w3r5-v0": {"view": 0, "body": "<path d=\"M0 0h1\"/>"}}"#).is_err());
    assert!(
        register_provider_icons_json(r#"{"test-w3r5-vneg": {"view": -4, "body": "<path d=\"M0 0h1\"/>"}}"#).is_err()
    );
    assert!(
        register_provider_icons_json(r#"{"test-w3r5-vbig": {"view": 16385, "body": "<path d=\"M0 0h1\"/>"}}"#).is_err()
    );
    assert!(register_provider_icons_json(r#"{"test-w3r5-empty": {"view": 24, "body": ""}}"#).is_err());
    assert!(register_provider_icons_json(r#"{"test-w3r5-bad-t": 42}"#).is_err());

    // Invalid / truncated / unsafe SVG bodies must be rejected before committing.
    for bad_body in [
        r#"<path d=\"M\"/>"#,
        r#"<path d=\"M0 0L\"/>"#,
        r#"<path d=\"M0 0A1 1 0 2 0 1 1\"/>"#,
        r#"<path/>"#,
        r#"<g><path d=\"M0 0h1\"/>"#,
        r#"<script>x</script><path d=\"M0 0h1\"/>"#,
        r#"<path d=\"M0 0h1\" onclick=\"x\"/>"#,
        r#"<g></g>"#,
    ] {
        let json = format!(r#"{{"test-w3r5-bad-svg": {{"view": 24, "body": "{bad_body}"}}}}"#);
        assert!(register_provider_icons_json(&json).is_err(), "should reject SVG body {bad_body}");
    }
    assert!(named("test-w3r5-bad-svg").is_none());

    // Alias cycles (self-cycle, 2-cycle, inline self-cycle, excessive depth) are rejected atomically.
    assert!(register_provider_icons_json(r#"{"test-w3r5-self": "test-w3r5-self"}"#).is_err());
    assert!(register_provider_icons_json(r#"{"synthetic": "synthetic"}"#).is_err());
    let cycle_with_sibling = r#"{
        "test-w3r5-atomic-cyc": { "view": 24.0, "body": "<path d=\"M0 0h1v1Z\" fill=\"currentColor\"/>" },
        "test-w3r5-cyc-a": "test-w3r5-cyc-b",
        "test-w3r5-cyc-b": "test-w3r5-cyc-a"
    }"#;
    assert!(register_provider_icons_json(cycle_with_sibling).is_err());
    assert!(named("test-w3r5-atomic-cyc").is_none());

    // Chain exceeding MAX_ALIAS_DEPTH is rejected.
    let deep: Vec<(String, Value)> = (0..=MAX_ALIAS_DEPTH)
        .map(|i| {
            let target =
                if i == MAX_ALIAS_DEPTH { "synthetic".to_owned() } else { format!("test-w3r5-deep-{}", i + 1) };
            (format!("test-w3r5-deep-{i}"), Value::String(target))
        })
        .collect();
    let deep_json = rune_json::to_string(&Value::Object(deep)).unwrap();
    assert!(register_provider_icons_json(&deep_json).is_err());

    // Dangling alias rolls back valid sibling.
    let bad_with_sibling = r#"{
        "test-w3r5-atomic": { "view": 24.0, "body": "<path d=\"M0 0h1v1Z\" fill=\"currentColor\"/>" },
        "test-w3r5-dangling": "nonexistent-target"
    }"#;
    assert!(register_provider_icons_json(bad_with_sibling).is_err());
    assert!(named("test-w3r5-atomic").is_none());
}

#[test]
fn register_provider_icons_enforces_size_and_cumulative_caps_atomically() {
    // Reject > MAX_PACK_JSON_BYTES before JSON parsing.
    let huge = " ".repeat(MAX_PACK_JSON_BYTES + 1);
    assert!(register_provider_icons_json(&huge).is_err());

    // Reject oversized id (> MAX_NAME_BYTES) and oversized body (> MAX_BODY_BYTES).
    let long_id = "a".repeat(MAX_NAME_BYTES + 1);
    let long_id_json = format!(r#"{{"{long_id}": {{"view": 24, "body": "<path d=\"M0 0h1\"/>"}}}}"#);
    assert!(register_provider_icons_json(&long_id_json).is_err());

    let pad = " ".repeat(MAX_BODY_BYTES);
    let long_body_json = format!(r#"{{"test-w3r5-big-body": {{"view": 24, "body": "<path d=\"M0 0h1\"/>{pad}"}}}}"#);
    assert!(register_provider_icons_json(&long_body_json).is_err());

    // Public API rejects a single pack exceeding MAX_DYNAMIC_ICONS atomically without polluting global state.
    let over_cap: Vec<(String, Value)> = (0..=MAX_DYNAMIC_ICONS)
        .map(|i| (format!("test-w3r5-cap-{i}"), Value::String("synthetic".to_owned())))
        .collect();
    let over_cap_json = rune_json::to_string(&Value::Object(over_cap)).unwrap();
    assert!(register_provider_icons_json(&over_cap_json).is_err());
    assert!(named("test-w3r5-cap-0").is_none());

    // Isolated registry verifies cumulative multi-call icon count and leaked-byte caps.
    let mut state = DynamicProviderIcons::new();
    let batch1: Vec<(String, Value)> =
        (0..600).map(|i| (format!("iso-a-{i}"), Value::String("synthetic".to_owned()))).collect();
    let batch1_json = rune_json::to_string(&Value::Object(batch1)).unwrap();
    assert_eq!(register_into(&mut state, &batch1_json).unwrap(), 600);
    assert_eq!(state.icons.len(), 600);

    let batch2: Vec<(String, Value)> =
        (0..500).map(|i| (format!("iso-b-{i}"), Value::String("synthetic".to_owned()))).collect();
    let batch2_json = rune_json::to_string(&Value::Object(batch2)).unwrap();
    assert!(register_into(&mut state, &batch2_json).is_err());
    assert_eq!(state.icons.len(), 600);

    // Cumulative leaked-bytes cap blocks an insertion that would exceed MAX_LEAKED_BYTES.
    state.leaked_bytes = MAX_LEAKED_BYTES - 16;
    let one = r#"{"iso-over-bytes":{"view":24.0,"body":"<path d=\"M0 0h1v1Z\"/>"}}"#;
    assert!(register_into(&mut state, one).is_err());
    assert!(!state.icons.contains_key("iso-over-bytes"));
}

#[cfg(not(feature = "slim-web-icons"))]
#[test]
fn full_catalog_deduplicates_shared_bodies_and_exports_valid_json() {
    assert_eq!(NAMES.len(), 104);

    for id in NAMES {
        let icon = named(id).unwrap();
        assert!(icon.view > 0.0 && icon.view <= MAX_VIEW_BOX, "{id} view out of range");
        validate_svg_body(icon.name, icon.body).unwrap_or_else(|e| panic!("provider {id}: {e}"));
    }

    let shared_groups: &[&[&str]] = &[
        &["alibaba", "alibaba-cn"],
        &["cloudflare-ai-gateway", "cloudflare-workers-ai"],
        &["llama", "meta"],
        &["minimax", "minimax-cn"],
        &["moonshotai", "moonshotai-cn", "kimi-for-coding"],
        &["siliconflow", "siliconflow-cn"],
        &["synthetic", "chutes", "cortecs", "lmstudio", "morph", "requesty", "wandb"],
        &["zai", "zai-coding-plan", "zhipuai", "zhipuai-coding-plan", "kuae-cloud-coding-plan"],
    ];
    for group in shared_groups {
        let first = named(group[0]).unwrap();
        for &member in &group[1..] {
            let icon = named(member).unwrap();
            assert_eq!(icon.name, member);
            assert_eq!(icon.view, first.view);
            assert!(
                std::ptr::eq(icon.body.as_ptr(), first.body.as_ptr()),
                "{member} should share body bytes with {}",
                group[0]
            );
        }
    }

    // Auto-traced lucidquery mark stays compact (< 2 KiB vs original ~80 KiB).
    let lucid = named("lucidquery").unwrap();
    assert!(lucid.body.len() < 2048, "lucidquery body unexpectedly large: {} B", lucid.body.len());

    let exported = super::export_extra_json();
    let parsed = rune_json::parse_owned(&exported).expect("valid exported JSON");
    assert_eq!(parsed.as_object().expect("JSON object").len(), 88);
    assert_eq!(parsed.get("chutes").and_then(Value::as_str), Some("synthetic"));
    assert_eq!(parsed.get("kimi-for-coding").and_then(Value::as_str), Some("moonshotai"));
    assert_eq!(register_provider_icons_json(&exported).expect("round-trip"), 0);
}

#[cfg(feature = "slim-web-icons")]
#[test]
fn slim_mode_omits_non_core_until_registered() {
    assert_eq!(NAMES.len(), 16);
    assert!(named("baseten").is_none());
    assert!(named("berget").is_none());

    let pack = r#"{
        "berget": { "view": 24.0, "body": "<path d=\"M4 4h16v16H4Z\" fill=\"currentColor\"/>" },
        "berget-clone": "berget"
    }"#;
    assert_eq!(register_provider_icons_json(pack).expect("register"), 2);
    let berget = named("berget").expect("berget loaded");
    let clone = named("berget-clone").expect("clone loaded");
    assert_eq!(berget.name, "berget");
    assert_eq!(clone.name, "berget-clone");
    assert!(std::ptr::eq(berget.body.as_ptr(), clone.body.as_ptr()));
}

#[test]
fn streaming_provider_parser_handles_escapes_unknown_fields_and_rejects_trailing_garbage() {
    let mut state = DynamicProviderIcons::new();
    // Out-of-order fields ("body" before "view"), unknown extra metadata, unicode escapes, and
    // duplicate keys (last wins).
    let pack = r#"{
        "stream-esc": {
            "view": 32,
            "body": "<path d=\"M0 0h2v2H0Z\"/>"
        },
        "stream-esc": {
            "extra": [1, true, null, {"nested": "ignored"}],
            "body": "\u003cpath d=\"M1 1h10v10H1Z\"/\u003e",
            "view": 1.6e1
        },
        "stream-alias": "synthetic",
        "stream-alias": "stream-esc"
    }"#;
    assert_eq!(register_into(&mut state, pack).expect("streaming escapes + duplicate keys"), 2);
    assert_eq!(state.icons["stream-esc"].view, 16.0);
    assert_eq!(state.icons["stream-esc"].body, r#"<path d="M1 1h10v10H1Z"/>"#);
    assert!(std::ptr::eq(state.icons["stream-alias"].body.as_ptr(), state.icons["stream-esc"].body.as_ptr()));

    // Trailing garbage, lone surrogates, and deeply nested unknown values are rejected cleanly.
    assert!(register_into(&mut state, r#"{"a": "synthetic"} trailing"#).is_err());
    assert!(register_into(&mut state, r#"{"a": "\uD800"}"#).is_err());
    let deep_unknown = format!(
        r#"{{"a": {{"view": 16, "body": "<path d=\"M0 0h1\"/>", "meta": {}{}}}}}"#,
        "[".repeat(200),
        "]".repeat(200)
    );
    assert!(register_into(&mut state, &deep_unknown).is_err());
}

#[cfg(not(feature = "slim-web-icons"))]
#[test]
fn packed_extra_icons_match_reference_slice() {
    use super::catalog;

    assert_eq!(catalog::EXTRA_ICONS.len(), 88);
    assert_eq!(catalog::EXTRA_OFFS.len(), catalog::EXTRA_ICONS.len() + 1);
    assert_eq!(catalog::EXTRA_ALIAS_OFFS.len(), catalog::EXTRA_ICONS.len() + 1);
    assert_eq!(usize::from(*catalog::EXTRA_OFFS.last().unwrap()), catalog::EXTRA_KEYS.len());
    assert_eq!(usize::from(*catalog::EXTRA_ALIAS_OFFS.last().unwrap()), catalog::EXTRA_ALIAS_KEYS.len());
    for (index, &(expected_icon, expected_alias)) in catalog::EXTRA_ICONS.iter().enumerate() {
        let (icon, alias) = super::extra_entry(index).expect("packed extra icon entry");
        assert!(std::ptr::eq(icon, expected_icon), "extra icon {} pointer mismatch", expected_icon.name);
        assert_eq!(alias, expected_alias, "extra icon {} alias mismatch", expected_icon.name);
    }
    assert!(super::extra_entry(catalog::EXTRA_ICONS.len()).is_none());
}
