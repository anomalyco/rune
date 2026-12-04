//! Type-select matches labels case-insensitively without lowercasing each candidate.

use super::keys::lower_starts_with;

#[test]
fn lower_starts_with_folds_case() {
    assert!(lower_starts_with("Alpha", "al"));
    assert!(lower_starts_with("alpha", "AL"));
    assert!(lower_starts_with("Éclair", "é"));
    assert!(lower_starts_with("İstanbul", "i"), "a two-char lowercase still matches its first char");
    assert!(!lower_starts_with("beta", "al"));
    assert!(lower_starts_with("anything", ""));
    assert!(!lower_starts_with("a", "ab"));
}
