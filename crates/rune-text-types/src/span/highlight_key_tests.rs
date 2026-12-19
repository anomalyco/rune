use std::borrow::{Borrow, Cow};
use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use rune_core::color::Color;

use super::{HighlightKey, INLINE_CAP};
use crate::TextHighlight;

fn hash_of(value: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

#[test]
fn size_and_niche_match_string() {
    assert_eq!(size_of::<HighlightKey>(), size_of::<String>());
    assert_eq!(
        size_of::<Option<HighlightKey>>(),
        size_of::<Option<String>>()
    );
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(INLINE_CAP, 22);
        assert_eq!(size_of::<HighlightKey>(), 24);
        assert_eq!(size_of::<Option<HighlightKey>>(), 24);
    }
    #[cfg(target_pointer_width = "32")]
    {
        assert_eq!(INLINE_CAP, 10);
        assert_eq!(size_of::<HighlightKey>(), 12);
        assert_eq!(size_of::<Option<HighlightKey>>(), 12);
    }
}

#[test]
fn inline_and_shared_boundary_including_utf8() {
    let empty = HighlightKey::default();
    assert!(empty.is_inline());
    assert!(empty.is_empty());
    assert_eq!(empty.heap_bytes(), 0);
    assert_eq!(empty.as_str(), "");

    for len in 0..=INLINE_CAP + 4 {
        let raw = "a".repeat(len);
        let key = HighlightKey::new(&raw);
        assert_eq!(key.as_str(), raw.as_str());
        assert_eq!(key.len(), len);
        if len <= INLINE_CAP {
            assert!(key.is_inline(), "len {len} should stay inline");
            assert_eq!(key.heap_bytes(), 0);
        } else {
            assert!(!key.is_inline(), "len {len} should spill to Arc<str>");
            assert_eq!(key.heap_bytes(), len);
        }
    }

    // Two-byte UTF-8 characters (`é`) right at and just past `INLINE_CAP` (22 or 10).
    let utf8_at = "é".repeat(INLINE_CAP / 2);
    assert_eq!(utf8_at.len(), INLINE_CAP);
    let key_at = HighlightKey::new(&utf8_at);
    assert!(key_at.is_inline());
    assert_eq!(key_at.as_str(), utf8_at.as_str());
    assert_eq!(key_at.heap_bytes(), 0);

    let utf8_over = format!("{utf8_at}é");
    let key_over = HighlightKey::new(&utf8_over);
    assert!(!key_over.is_inline());
    assert_eq!(key_over.as_str(), utf8_over.as_str());
    assert_eq!(key_over.heap_bytes(), utf8_over.len());
}

#[test]
fn conversions_and_shared_arc_reuse() {
    let short = "hit-1";
    let short_string = short.to_owned();
    let short_box: Box<str> = short.into();
    let short_arc: Arc<str> = Arc::from(short);
    for key in [
        HighlightKey::from(short),
        HighlightKey::from(short_string.clone()),
        HighlightKey::from(&short_string),
        HighlightKey::from(Cow::Borrowed(short)),
        HighlightKey::from(Cow::Owned(short_string.clone())),
        HighlightKey::from(short_box),
        HighlightKey::from(Arc::clone(&short_arc)),
        HighlightKey::from(&short_arc),
    ] {
        assert!(key.is_inline());
        assert_eq!(key.heap_bytes(), 0);
        assert_eq!(key, short);
        assert_eq!(key, *short);
        assert_eq!(key, short_string);
    }

    let long = "x".repeat(INLINE_CAP + 8);
    let long_string = long.clone();
    let long_box: Box<str> = long.as_str().into();
    let long_arc: Arc<str> = Arc::from(long.as_str());
    let from_arc = HighlightKey::from(Arc::clone(&long_arc));
    let from_arc_ref = HighlightKey::from(&long_arc);
    let cloned = from_arc.clone();
    assert!(Arc::ptr_eq(from_arc.shared_arc().unwrap(), &long_arc));
    assert!(Arc::ptr_eq(from_arc_ref.shared_arc().unwrap(), &long_arc));
    assert!(Arc::ptr_eq(cloned.shared_arc().unwrap(), &long_arc));

    for key in [
        HighlightKey::from(long.as_str()),
        HighlightKey::from(long_string.clone()),
        HighlightKey::from(&long_string),
        HighlightKey::from(Cow::Borrowed(long.as_str())),
        HighlightKey::from(Cow::Owned(long_string.clone())),
        HighlightKey::from(long_box),
        from_arc,
        from_arc_ref,
        cloned,
    ] {
        assert!(!key.is_inline());
        assert_eq!(key.heap_bytes(), long.len());
        assert_eq!(key, long.as_str());
        assert_eq!(key, long_string);
    }
}

#[test]
fn ordering_hashing_formatting_and_text_highlight_integration() {
    let a = HighlightKey::from("alpha");
    let b = HighlightKey::from("beta");
    let long = "z".repeat(INLINE_CAP + 5);
    let c = HighlightKey::from(long.as_str());
    assert!(a < b && b < c);
    assert_eq!(hash_of(&a), hash_of("alpha"));
    assert_eq!(hash_of(&c), hash_of(long.as_str()));
    assert_eq!(format!("{a}"), "alpha");
    assert_eq!(format!("{a:?}"), "\"alpha\"");
    assert_eq!(<HighlightKey as Borrow<str>>::borrow(&a), "alpha");
    assert_eq!(<HighlightKey as AsRef<str>>::as_ref(&a), "alpha");

    let mut set = HashSet::new();
    set.insert(a);
    set.insert(c);
    assert!(set.contains("alpha"));
    assert!(set.contains(long.as_str()));

    let hl = TextHighlight::new(0..4, Color::WHITE).key(long.as_str());
    let hl_clone = hl.clone();
    assert_eq!(hl.key.as_deref(), Some(long.as_str()));
    assert_eq!(hl.key, Some(long.into()));
    assert_eq!(hl, hl_clone);
    assert!(Arc::ptr_eq(
        hl.key.as_ref().unwrap().shared_arc().unwrap(),
        hl_clone.key.as_ref().unwrap().shared_arc().unwrap(),
    ));
}
