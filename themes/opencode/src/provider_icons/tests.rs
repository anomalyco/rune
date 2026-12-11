use super::{FALLBACK, NAMES, has_registered_pack, named, register_provider_icons_json};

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
        assert!(icon.view > 0.0 && !icon.body.is_empty());
    }
    assert_eq!(FALLBACK.name, "synthetic");
}

#[test]
fn register_provider_icons_json_supports_definitions_and_aliases() {
    let pack = r#"{
        "test-w3r5-beta": "test-w3r5-alpha",
        "test-w3r5-synth": "synthetic",
        "test-w3r5-alpha": { "view": 24.0, "body": "<path d=\"M2 2h20v20H2Z\" fill=\"currentColor\"/>" }
    }"#;
    let added = register_provider_icons_json(pack).expect("valid pack registers");
    assert_eq!(added, 3);
    assert!(has_registered_pack());

    let alpha = named("test-w3r5-alpha").expect("alpha registered");
    let beta = named("test-w3r5-beta").expect("beta alias registered");
    let synth = named("test-w3r5-synth").expect("inline alias registered");

    assert_eq!(alpha.name, "test-w3r5-alpha");
    assert_eq!(alpha.view, 24.0);
    assert_eq!(beta.name, "test-w3r5-beta");
    assert_eq!(beta.view, alpha.view);
    assert_eq!(beta.body, alpha.body);
    assert!(std::ptr::eq(beta.body.as_ptr(), alpha.body.as_ptr()));
    assert_eq!(synth.name, "test-w3r5-synth");
    assert!(std::ptr::eq(synth.body.as_ptr(), FALLBACK.body.as_ptr()));

    // Idempotent re-registration does not leak or change pointers.
    assert_eq!(register_provider_icons_json(pack).expect("idempotent"), 0);
    assert!(std::ptr::eq(named("test-w3r5-alpha").unwrap(), alpha));
    assert!(std::ptr::eq(named("test-w3r5-beta").unwrap(), beta));
}

#[test]
fn register_provider_icons_json_rejects_malformed_packs_atomically() {
    assert!(register_provider_icons_json("not json").is_err());
    assert!(register_provider_icons_json("[]").is_err());
    assert!(register_provider_icons_json(r#"{"": {"view": 24, "body": "<path/>"}}"#).is_err());
    assert!(register_provider_icons_json(r#"{"test-w3r5-bad-v": {"view": 0, "body": "<path/>"}}"#).is_err());
    assert!(register_provider_icons_json(r#"{"test-w3r5-bad-v2": {"view": -4, "body": "<path/>"}}"#).is_err());
    assert!(register_provider_icons_json(r#"{"test-w3r5-bad-b": {"view": 24, "body": ""}}"#).is_err());
    assert!(register_provider_icons_json(r#"{"test-w3r5-bad-t": 42}"#).is_err());

    let bad_with_sibling = r#"{
        "test-w3r5-atomic": { "view": 24.0, "body": "<path d=\"M0 0h1v1Z\" fill=\"currentColor\"/>" },
        "test-w3r5-dangling": "nonexistent-target"
    }"#;
    assert!(register_provider_icons_json(bad_with_sibling).is_err());
    assert!(named("test-w3r5-atomic").is_none());
}

#[cfg(not(feature = "slim-web-icons"))]
#[test]
fn full_catalog_deduplicates_shared_bodies_and_exports_valid_json() {
    assert_eq!(NAMES.len(), 104);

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
    let parsed: serde_json::Value = serde_json::from_str(&exported).expect("valid exported JSON");
    let obj = parsed.as_object().expect("JSON object");
    assert_eq!(obj.len(), 88);
    assert_eq!(obj.get("chutes").and_then(serde_json::Value::as_str), Some("synthetic"));
    assert_eq!(obj.get("kimi-for-coding").and_then(serde_json::Value::as_str), Some("moonshotai"));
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
