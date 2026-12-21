use super::*;

#[test]
fn merge_replacement_pairs_respects_disabled_dedup_and_precedence() {
    let defaults = vec![
        ("omw".into(), "On my way!".into(), true),
        ("brb".into(), "Be right back".into(), false),
        ("".into(), "ignored".into(), true),
        ("same".into(), "same".into(), true),
        ("omw".into(), "Duplicate".into(), true),
    ];
    let checker = vec![
        ("omw".into(), "Older value".into()),
        ("brb".into(), "Stale enabled".into()),
        ("ty".into(), "Thank you!".into()),
        ("noop".into(), "noop".into()),
    ];
    assert_eq!(
        merge_replacement_pairs(defaults, checker),
        vec![
            ("omw".into(), "On my way!".into()),
            ("ty".into(), "Thank you!".into()),
        ]
    );
}

#[test]
fn test_override_guards_restore_previous_state_on_drop() {
    let before_prefs = system_substitution_prefs();
    {
        let _g = with_test_substitution_prefs(SystemSubstitutionPrefs {
            smart_quotes: true,
            smart_dashes: true,
            text_replacement: true,
            smart_period: true,
        });
        assert_eq!(
            system_substitution_prefs(),
            SystemSubstitutionPrefs {
                smart_quotes: true,
                smart_dashes: true,
                text_replacement: true,
                smart_period: true,
            }
        );
    }
    assert_eq!(system_substitution_prefs(), before_prefs);

    {
        let _g = with_test_replacements(vec![("omw".into(), "On my way!".into())]);
        assert_eq!(user_replacements(), vec![("omw".into(), "On my way!".into())]);
    }

    {
        let _g = with_test_quotes([
            "\u{00AB}".into(),
            "\u{00BB}".into(),
            "\u{2039}".into(),
            "\u{203A}".into(),
        ]);
        assert_eq!(
            user_quotes("fr"),
            Some([
                "\u{00AB}".into(),
                "\u{00BB}".into(),
                "\u{2039}".into(),
                "\u{203A}".into(),
            ])
        );
    }
}

#[test]
fn merge_replacement_pairs_preserves_order_and_dedups_checker() {
    let defaults = vec![
        ("z".into(), "Z1".into(), true),
        ("a".into(), "A1".into(), true),
        ("m".into(), "off".into(), false),
        ("a".into(), "A2".into(), true),
    ];
    let checker = vec![
        ("b".into(), "B1".into()),
        ("".into(), "empty".into()),
        ("m".into(), "stale".into()),
        ("b".into(), "B2".into()),
        ("c".into(), "C1".into()),
        ("z".into(), "Z2".into()),
    ];
    assert_eq!(
        merge_replacement_pairs(defaults, checker),
        vec![
            ("z".into(), "Z1".into()),
            ("a".into(), "A1".into()),
            ("b".into(), "B1".into()),
            ("c".into(), "C1".into()),
        ]
    );
}
