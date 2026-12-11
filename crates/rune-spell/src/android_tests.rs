//! Pure-Rust unit tests for the Android `SpellCheckerSession` backend: UTF-16 <-> UTF-8 span
//! conversion (ASCII, multi-byte UTF-8, astral emoji surrogate pairs, out-of-bounds clamping),
//! suggestion deduplication/capping, learned words, and stale `request_id` discarding.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::android::{
    MAX_IN_FLIGHT, RawAndroidSpan, SessionState, Utf16SpanMapper, normalize_suggestions,
};
use super::MAX_SUGGESTIONS;

fn span(offset_utf16: i32, length_utf16: i32, suggestions: &[&str]) -> RawAndroidSpan {
    RawAndroidSpan {
        offset_utf16,
        length_utf16,
        suggestions: suggestions.iter().map(|s| (*s).to_owned()).collect(),
    }
}

fn counting_wake() -> (Arc<rune_core::live::Wake>, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let wake = rune_core::live::Wake::new(Arc::new(move || {
        hits_clone.fetch_add(1, Ordering::AcqRel);
    }));
    (wake, hits)
}

#[test]
fn utf16_span_conversion_handles_ascii_multibyte_and_astral_emoji() {
    // 1. Pure ASCII
    let ascii = "helo world wrld";
    let m_ascii = Utf16SpanMapper::new(ascii);
    assert_eq!(m_ascii.to_utf8_range(0, 4), Some((0, 4)));
    assert_eq!(&ascii[0..4], "helo");
    assert_eq!(m_ascii.to_utf8_range(11, 4), Some((11, 15)));
    assert_eq!(&ascii[11..15], "wrld");

    // 2. Multi-byte BMP UTF-8 (2-byte accented Latin + 3-byte CJK)
    let multi = "café teh 日本語 wrld";
    let m_multi = Utf16SpanMapper::new(multi);
    // UTF-16 indices: c(0) a(1) f(2) é(3) ' '(4) t(5) e(6) h(7) ' '(8) 日(9) 本(10) 語(11) ' '(12) w(13) r(14) l(15) d(16)
    let (a, b) = m_multi.to_utf8_range(5, 3).expect("teh after accented word");
    assert_eq!(&multi[a..b], "teh");
    let (c, d) = m_multi.to_utf8_range(13, 4).expect("wrld after CJK");
    assert_eq!(&multi[c..d], "wrld");

    // 3. Astral emoji (each emoji is 4 UTF-8 bytes and 2 UTF-16 code units / surrogate pair)
    let emoji = "🎉 teh 🚀 wrld 👩‍🚀";
    let m_emoji = Utf16SpanMapper::new(emoji);
    // UTF-16: 🎉(0..2) ' '(2) t(3) e(4) h(5) ' '(6) 🚀(7..9) ' '(9) w(10) r(11) l(12) d(13)
    let (ea, eb) = m_emoji.to_utf8_range(3, 3).expect("teh after astral emoji");
    assert_eq!(&emoji[ea..eb], "teh");
    let (ec, ed) = m_emoji.to_utf8_range(10, 4).expect("wrld after second astral emoji");
    assert_eq!(&emoji[ec..ed], "wrld");
    let (e0, e1) = m_emoji.to_utf8_range(0, 2).expect("exact surrogate pair span");
    assert_eq!(&emoji[e0..e1], "🎉");

    // 4. Mid-surrogate offsets (malformed OEM spellchecker splitting a surrogate pair)
    // Must snap to valid UTF-8 char boundaries and never slice mid-character.
    let (s0, s1) = m_emoji.to_utf8_range(0, 1).expect("high surrogate only snaps to full emoji");
    assert_eq!(&emoji[s0..s1], "🎉");
    let (l0, l1) = m_emoji.to_utf8_range(1, 2).expect("low surrogate + space snaps cleanly");
    assert!(emoji.is_char_boundary(l0) && emoji.is_char_boundary(l1));
    assert_eq!(&emoji[l0..l1], "🎉 ");
}

#[test]
fn utf16_span_conversion_clamps_out_of_bounds_and_rejects_invalid_spans() {
    let text = "a😀b";
    // UTF-16 length is 4: a(0), 😀(1..3), b(3).
    let mapper = Utf16SpanMapper::new(text);

    // End past UTF-16 length clamps cleanly to text.len().
    assert_eq!(mapper.to_utf8_range(3, 50), Some((5, 6)));
    assert_eq!(&text[5..6], "b");

    // Negative start partially overlapping start clamps start to 0.
    assert_eq!(mapper.to_utf8_range(-2, 3), Some((0, 1)));
    assert_eq!(&text[0..1], "a");

    // Entirely negative, past-end, zero-length, negative-length, and overflow spans return None.
    assert_eq!(mapper.to_utf8_range(-5, 2), None);
    assert_eq!(mapper.to_utf8_range(4, 1), None);
    assert_eq!(mapper.to_utf8_range(100, 3), None);
    assert_eq!(mapper.to_utf8_range(0, 0), None);
    assert_eq!(mapper.to_utf8_range(1, -3), None);
    assert_eq!(mapper.to_utf8_range(i32::MAX, i32::MAX), None);
    assert_eq!(mapper.to_utf8_range(i32::MIN, 5), None);

    // Empty text always yields None.
    let empty = Utf16SpanMapper::new("");
    assert_eq!(empty.to_utf8_range(0, 1), None);
}

#[test]
fn suggestions_deduplicate_filter_original_and_cap_at_max() {
    let raw: Vec<String> = [
        "",
        "   ",
        "teh",
        " the ",
        "tea",
        "the",
        "ten",
        "in fact",
        "tea",
        "tie",
        "toe",
        "extra",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();

    let norm = normalize_suggestions("teh", &raw, MAX_SUGGESTIONS);
    assert_eq!(norm, vec!["the", "tea", "ten", "in fact", "tie"]);
    assert_eq!(norm.len(), MAX_SUGGESTIONS);
    assert!(normalize_suggestions("teh", &raw, 0).is_empty());
}

#[test]
fn stale_unknown_duplicate_superseded_and_invalidated_request_ids_are_discarded() {
    let (wake, hits) = counting_wake();
    let mut state = SessionState::new();

    // 1. Unknown / zero request_id is rejected.
    assert!(state.deliver(0, 0, &[span(0, 3, &["the"])]).is_none());
    assert!(state.deliver(0, 999, &[span(0, 3, &["the"])]).is_none());

    // 2. Normal delivery works once; duplicate delivery of the same request_id is rejected.
    let req1 = state.enqueue(0, 10, "teh".to_owned(), Arc::downgrade(&wake), false);
    let batch = state
        .deliver(0, req1, &[span(0, 3, &["the", "tea", "the"])])
        .expect("fresh request_id must deliver");
    assert_eq!(batch.ranges, vec![(0, 3)]);
    assert!(batch.should_notify);
    assert_eq!(state.suggest("teh"), vec!["the", "tea"]);
    if let Some(w) = batch.wake {
        w.notify();
    }
    assert_eq!(hits.load(Ordering::Acquire), 1);

    assert!(
        state.deliver(0, req1, &[span(0, 3, &["ten"])]).is_none(),
        "duplicate delivery of completed request_id must be discarded"
    );
    assert_eq!(state.suggest("teh"), vec!["the", "tea"]);

    // 3. Re-enqueuing the same text_key supersedes the earlier request_id.
    let old_req = state.enqueue(0, 20, "helo".to_owned(), Arc::downgrade(&wake), false);
    let new_req = state.enqueue(0, 20, "helo".to_owned(), Arc::downgrade(&wake), false);
    assert!(new_req > old_req);
    assert!(
        state.deliver(0, old_req, &[span(0, 4, &["halo"])]).is_none(),
        "superseded request_id for same text_key must be discarded"
    );
    let latest = state
        .deliver(0, new_req, &[span(0, 4, &["hello"])])
        .expect("latest request_id must deliver");
    assert_eq!(latest.ranges, vec![(0, 4)]);
    assert_eq!(state.suggest("helo"), vec!["hello"]);

    // 4. Stale generation is discarded.
    let gen0_req = state.enqueue(0, 30, "wrld".to_owned(), Arc::downgrade(&wake), false);
    assert!(
        state.deliver(1, gen0_req, &[span(0, 4, &["world"])]).is_none(),
        "request from previous generation must be discarded"
    );

    // 5. invalidate() advances min_valid_request_id so in-flight replies are discarded and cached
    // suggestions are cleared.
    let pre_inv = state.enqueue(1, 40, "speling".to_owned(), Arc::downgrade(&wake), false);
    state.invalidate();
    assert!(state.deliver(1, pre_inv, &[span(0, 7, &["spelling"])]).is_none());
    assert!(state.suggest("helo").is_empty());

    // 6. Eviction beyond MAX_IN_FLIGHT discards the oldest request_id while keeping newest ones.
    let mut ids = Vec::new();
    for i in 0..(MAX_IN_FLIGHT + 4) {
        ids.push(state.enqueue(
            2,
            1000 + i as u64,
            format!("typx{i}"),
            Arc::downgrade(&wake),
            false,
        ));
    }
    assert_eq!(state.pending_len(), MAX_IN_FLIGHT);
    assert!(
        state.deliver(2, ids[0], &[span(0, 5, &["typo"])]).is_none(),
        "evicted oldest request_id must be discarded"
    );
    let newest_id = *ids.last().expect("newest id");
    assert!(
        state.deliver(2, newest_id, &[span(0, 5, &["typo"])]).is_some(),
        "newest request_id within cap must deliver"
    );
}

#[test]
fn concurrent_fields_and_learned_words_work_cleanly() {
    let (wake, _) = counting_wake();
    let mut state = SessionState::new();

    // Two distinct fields checked in the same frame both deliver cleanly.
    let req_a = state.enqueue(0, 101, "Subjct".to_owned(), Arc::downgrade(&wake), false);
    let req_b = state.enqueue(0, 102, "🎉 Bdy".to_owned(), Arc::downgrade(&wake), false);

    let batch_a = state
        .deliver(0, req_a, &[span(0, 6, &["Subject"])])
        .expect("field A delivers");
    let batch_b = state
        .deliver(0, req_b, &[span(3, 3, &["Body"])])
        .expect("field B delivers");
    assert_eq!(batch_a.ranges, vec![(0, 6)]);
    assert_eq!(batch_b.ranges, vec![(5, 8)]);
    assert_eq!(state.suggest("Subjct"), vec!["Subject"]);
    assert_eq!(state.suggest("Bdy"), vec!["Body"]);

    // Clean text with no previous marks does not request an unnecessary wake.
    let req_clean = state.enqueue(0, 103, "hello world".to_owned(), Arc::downgrade(&wake), false);
    let clean_batch = state.deliver(0, req_clean, &[]).expect("clean text delivers");
    assert!(clean_batch.ranges.is_empty());
    assert!(!clean_batch.should_notify);

    // Clean text clearing previous marks DOES request a wake so stale underlines clear.
    let req_clear = state.enqueue(0, 104, "hello world".to_owned(), Arc::downgrade(&wake), true);
    let clear_batch = state.deliver(0, req_clear, &[]).expect("clear marks delivers");
    assert!(clear_batch.ranges.is_empty());
    assert!(clear_batch.should_notify);

    // Learning a word removes its suggestions and filters it from future deliveries.
    state.learn("Subjct");
    assert!(state.suggest("Subjct").is_empty());
    let req_after = state.enqueue(0, 105, "Subjct Bdy".to_owned(), Arc::downgrade(&wake), false);
    let after_batch = state
        .deliver(
            0,
            req_after,
            &[span(0, 6, &["Subject"]), span(7, 3, &["Body"])],
        )
        .expect("post-learn delivers");
    assert_eq!(after_batch.ranges, vec![(7, 10)]);
    assert!(state.suggest("Subjct").is_empty());
    assert_eq!(state.suggest("Bdy"), vec!["Body"]);
}