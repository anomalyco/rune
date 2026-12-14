use std::num::NonZeroUsize;

use super::default_jobs_from;

#[test]
fn default_jobs_uses_available_parallelism_when_unset() {
    let expected = std::thread::available_parallelism()
        .map(NonZeroUsize::get)
        .unwrap_or(4);
    assert_eq!(default_jobs_from(None, None), expected);
    assert!(default_jobs_from(None, None) >= 1);
}

#[test]
fn default_jobs_prefers_valid_env_overrides() {
    assert_eq!(
        default_jobs_from(Some("6".to_string()), Some("3".to_string())),
        6
    );
    assert_eq!(
        default_jobs_from(Some(" 0 ".to_string()), Some("5".to_string())),
        5
    );
    assert_eq!(
        default_jobs_from(Some("not-a-number".to_string()), Some("8".to_string())),
        8
    );
}
