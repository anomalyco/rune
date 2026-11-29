use super::cache::{Finished, Rows};
use super::*;

fn key(src: &str) -> MathKey {
    MathKey::new(src, 14.0, Color::WHITE, 2.0)
}

#[test]
fn touching_moves_an_entry_to_the_back_of_the_lru_and_removing_drops_it() {
    let mut c = MathCache::default();
    for s in ["a", "b", "c"] {
        c.insert(key(s), CacheEntry::Failed);
    }
    c.touch(&key("a"));
    assert_eq!(c.lru_keys(), [key("b"), key("c"), key("a")]);
    c.remove_entry(&key("b"));
    assert_eq!(c.lru_keys(), [key("c"), key("a")]);
    c.insert(key("c"), CacheEntry::Pending);
    assert_eq!(c.lru_keys(), [key("a"), key("c")]);
    c.touch(&key("missing"));
    assert_eq!(c.lru_keys().len(), c.entries.len());
}

#[test]
fn a_full_cache_evicts_the_least_recently_used_entry_it_may() {
    let mut c = MathCache::default();
    for i in 0..256 {
        c.insert(key(&format!("s{i}")), CacheEntry::Failed);
    }
    c.insert(key("pending"), CacheEntry::Pending);
    c.commit = 100;
    c.touch(&key("s0"));
    c.insert(key("new"), CacheEntry::Failed);
    assert_eq!(c.entries.len(), 256);
    assert!(c.entries.contains_key(&key("s0")), "a touched entry stays");
    assert!(!c.entries.contains_key(&key("s1")), "the least recently used goes first");
    assert!(c.entries.contains_key(&key("pending")) && c.entries.contains_key(&key("new")));
    assert_eq!(c.lru_keys().len(), c.entries.len());
}

#[test]
fn finished_sources_stay_within_their_entry_and_byte_bounds() {
    let mut f = Finished::default();
    for i in 0..5000 {
        f.record(Arc::from(format!("x^{i}")));
    }
    assert_eq!(f.len(), 4096);
    assert_eq!(f.get("x^4999"), 5000);
    assert_eq!(f.get("x^904"), 905);
    assert_eq!(f.get("x^903"), 904, "a dropped source reads as the newest dropped count");

    let mut f = Finished::with_limits(1000, 3 * (100 + 64));
    for i in 0..10 {
        f.record(Arc::from(format!("{i:0>100}")));
    }
    assert_eq!(f.len(), 3);
    assert!(f.bytes() <= 3 * (100 + 64));
    let big: Arc<str> = Arc::from("y".repeat(10_000));
    f.record(big.clone());
    assert_eq!(f.len(), 1, "the newest stays even alone over the bound");
    assert_eq!(f.get(&big), 11);
}

#[test]
fn a_row_still_sees_a_finish_whose_record_was_dropped_and_moves_once() {
    let mut f = Finished::with_limits(2, usize::MAX);
    let s: Arc<str> = Arc::from("s");
    let mut waiting = vec![(s.clone(), f.get(&s))];
    f.record(s.clone());
    f.record(Arc::from("t"));
    f.record(Arc::from("u"));
    assert_eq!(f.len(), 2);
    assert!(f.advance(&mut waiting), "the finish of s moves the row though s was dropped");
    assert!(!f.advance(&mut waiting), "and only once");
    // Re-recording a source drops no other.
    f.record(Arc::from("u"));
    assert_eq!(f.len(), 2);
    // Dropping sources when every window rests moves rows waiting on them too.
    let t: Arc<str> = Arc::from("t");
    let mut on_t = vec![(t.clone(), 0)];
    f.retain(|src| &**src != "t");
    assert_eq!(f.len(), 1);
    assert!(f.advance(&mut on_t));
}

#[test]
fn rows_drop_only_the_least_recently_built_past_their_bound() {
    let mut r = Rows::with_limit(3);
    for k in ["a", "b", "c", "d"] {
        r.set_waiting(k, Vec::new());
    }
    assert_eq!(r.len(), 3);
    assert!(!r.contains("a") && r.contains("b") && r.contains("d"));
    r.set_waiting("b", Vec::new());
    r.set_waiting("e", Vec::new());
    assert!(!r.contains("c") && r.contains("b"), "building again counts as use");
}

#[test]
fn a_row_waiting_on_math_counts_as_used_when_its_version_is_read() {
    let mut r = Rows::with_limit(3);
    r.set_waiting("w", vec![(Arc::from("s"), 0)]);
    r.set_waiting("a", Vec::new());
    r.set_waiting("b", Vec::new());
    assert_eq!(r.version("w", |w| {
        w[0].1 = 7;
        true
    }), 1);
    assert_eq!(r.version("a", |_| unreachable!("a row with nothing waiting reads no finishes")), 0);
    r.set_waiting("c", Vec::new());
    assert!(r.contains("w") && !r.contains("a"));
    assert_eq!(r.version("w", |_| false), 1);
    assert_eq!(r.version("gone", |_| true), 0);
}

#[test]
fn collect_keeps_the_newest_rows_instead_of_starting_over() {
    for i in 0..5000 {
        collect(&format!("row{i}"), || ());
    }
    ROWS.with_borrow(|rows| {
        assert_eq!(rows.len(), 4096);
        assert!(rows.contains("row4999") && rows.contains("row904") && !rows.contains("row903"));
    });
}
