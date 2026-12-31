use super::{
    DrainedKeyAction, ModifierCandidate, candidate_modifiers, classify_drained_key,
    instantiate_modifier, should_reconnect_on_instantiate,
};

fn cand(modifier: &str, is_fallback: bool) -> ModifierCandidate {
    ModifierCandidate { modifier: modifier.to_owned(), is_fallback }
}

#[test]
fn xmodifiers_fcitx_is_primary_without_duplicate_empty() {
    let list = candidate_modifiers(Some("@im=fcitx"), Some("ibus"), Some("ibus"));
    assert_eq!(
        list,
        vec![cand("@im=fcitx", false), cand("@im=local", true), cand("@im=none", true)]
    );
    assert_eq!(instantiate_modifier(&list), Some("@im=fcitx"));
}

#[test]
fn xmodifiers_fcitx5_appends_fcitx_alias_and_watches_fcitx() {
    let list = candidate_modifiers(Some("@im=fcitx5"), None, None);
    assert_eq!(
        list,
        vec![
            cand("@im=fcitx5", false),
            cand("@im=fcitx", false),
            cand("@im=local", true),
            cand("@im=none", true),
        ]
    );
    assert_eq!(instantiate_modifier(&list), Some("@im=fcitx"));
}

#[test]
fn unset_xmodifiers_derives_from_gtk_and_qt_im_modules_deduplicated() {
    let from_gtk = candidate_modifiers(None, Some("fcitx5"), Some("fcitx"));
    assert_eq!(
        from_gtk,
        vec![
            cand("@im=fcitx", false),
            cand("", true),
            cand("@im=local", true),
            cand("@im=none", true),
        ]
    );
    assert_eq!(instantiate_modifier(&from_gtk), Some("@im=fcitx"));

    let from_qt = candidate_modifiers(Some("  "), Some("unknown"), Some("ibus"));
    assert_eq!(
        from_qt,
        vec![
            cand("@im=ibus", false),
            cand("", true),
            cand("@im=local", true),
            cand("@im=none", true),
        ]
    );
    assert_eq!(instantiate_modifier(&from_qt), Some("@im=ibus"));
}

#[test]
fn explicit_none_and_local_are_fallbacks_without_watching() {
    let none = candidate_modifiers(Some("@im=none"), Some("fcitx5"), None);
    assert_eq!(none, vec![cand("@im=none", true), cand("@im=local", true)]);
    assert_eq!(instantiate_modifier(&none), None);

    let local = candidate_modifiers(Some("@im=local"), None, Some("ibus"));
    assert_eq!(local, vec![cand("@im=local", true), cand("@im=none", true)]);
    assert_eq!(instantiate_modifier(&local), None);
}

#[test]
fn reconnect_predicate_upgrades_fallback_and_recovers_missing_or_destroyed() {
    assert!(should_reconnect_on_instantiate(false, false, false));
    assert!(should_reconnect_on_instantiate(true, true, false));
    assert!(should_reconnect_on_instantiate(true, false, true));
    assert!(!should_reconnect_on_instantiate(true, false, false));
}

#[test]
fn classify_drained_key_recovers_filtered_synthetic_commit_and_drops_filtered_replays() {
    assert_eq!(classify_drained_key(true, 0, false), DrainedKeyAction::LookupCommit);
    assert_eq!(classify_drained_key(true, 0, true), DrainedKeyAction::LookupCommit);
    assert_eq!(classify_drained_key(false, 0, false), DrainedKeyAction::Ignore);
    assert_eq!(classify_drained_key(false, 0, true), DrainedKeyAction::Ignore);
    assert_eq!(classify_drained_key(true, 65, false), DrainedKeyAction::Replay);
    assert_eq!(classify_drained_key(false, 65, false), DrainedKeyAction::Replay);
    assert_eq!(classify_drained_key(true, 65, true), DrainedKeyAction::Ignore);
    assert_eq!(classify_drained_key(false, 65, true), DrainedKeyAction::Ignore);
}
