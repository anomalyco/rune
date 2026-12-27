use super::*;

#[test]
fn active_feature_tags_lets_mono_style_reenable_ligatures_and_stops_on_malformed_css() {
    let base = TextStyle { family: Family::Mono, ..TextStyle::new(13.0, 400.0) };
    let default_tags = active_feature_tags(base, &[(*b"liga", 1)]);
    assert!(!default_tags.contains(&Tag::new(*b"liga")));
    assert!(!default_tags.contains(&Tag::new(*b"calt")));

    let enabled = TextStyle { features: "'liga' 1, 'calt' 1", ..base };
    let enabled_tags = active_feature_tags(enabled, &[]);
    assert!(enabled_tags.contains(&Tag::new(*b"liga")));
    assert!(enabled_tags.contains(&Tag::new(*b"calt")));
    assert!(!enabled_tags.contains(&Tag::new(*b"clig")));
    assert!(!enabled_tags.contains(&Tag::new(*b"dlig")));

    let malformed = TextStyle { features: "'ss01' 1, 'liga' 65536, 'tnum' 1", ..base };
    let malformed_tags = active_feature_tags(malformed, &[]);
    assert!(malformed_tags.contains(&Tag::new(*b"ss01")));
    assert!(!malformed_tags.contains(&Tag::new(*b"tnum")));
}
