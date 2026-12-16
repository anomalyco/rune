use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_core::lazy::{LazyCompleter, LazyError, LazyOptions, LazyState};

use super::{LocaleFetchTarget, LocaleLoader};
use crate::{Catalog, I18n, Key, LocaleInfo, Messages};

const fn span(start: u32, len: u32) -> [u8; 8] {
    let s = start.to_le_bytes();
    let l = len.to_le_bytes();
    [s[0], s[1], s[2], s[3], l[0], l[1], l[2], l[3]]
}

#[test]
fn catalog_load_auto_invalidates_readers_and_skips_duplicate_bumps() {
    static KEYS: [&str; 2] = ["greeting", "local"];
    static LOCALES: [LocaleInfo; 3] = [
        LocaleInfo::new("en", "en", "English", false),
        LocaleInfo::new("ar", "ar", "العربية", true),
        LocaleInfo::new("ar_eg", "ar-EG", "العربية (مصر)", true),
    ];
    static EN_SPANS: [[u8; 8]; 2] = [span(0, 5), span(5, 5)];
    static MESSAGES: [Messages; 3] = [
        Messages::new("HelloLocal", EN_SPANS.as_flattened()),
        Messages::later(),
        Messages::later(),
    ];
    static CATALOG: Catalog = Catalog::new(&KEYS, &[], &[], &LOCALES, &MESSAGES);
    static I18N: I18n = I18n::new(&CATALOG);

    let greeting = Key::named(&KEYS, "greeting");
    let local = Key::named(&KEYS, "local");

    assert!(I18N.set_locale(2));
    assert_eq!(CATALOG.missing_chain(2), vec![2, 1]);

    // Reading inside tracked_reads subscribes to BOTH I18n and Catalog without manual invalidate().
    let (before, reads_child) = rune_core::tracked_reads(|| I18N.text(local));
    assert_eq!(before, "\u{2066}Local\u{2069}");
    assert!(!reads_child.changed());

    let rev0 = I18N.locale_revision();
    CATALOG.load_json(2, r#"{"local": "مصري"}"#).expect("load ar-EG");
    assert_eq!(I18N.locale_revision(), rev0 + 1);
    assert!(reads_child.changed());
    assert_eq!(I18N.text(local), "مصري");
    assert_eq!(I18N.text(greeting), "\u{2066}Hello\u{2069}");

    // Loading a parent locale (`ar`) after its child (`ar-EG`) also auto-invalidates child readers.
    let (before_parent, reads_parent) = rune_core::tracked_reads(|| I18N.text(greeting));
    assert_eq!(before_parent, "\u{2066}Hello\u{2069}");
    assert!(!reads_parent.changed());

    let rev1 = I18N.locale_revision();
    let ar_spans = [span(0, "مرحبا".len() as u32), span(u32::MAX, 0)].concat();
    CATALOG
        .load_blob_owned(1, "مرحبا".to_owned(), ar_spans)
        .expect("load ar blob");
    assert_eq!(I18N.locale_revision(), rev1 + 1);
    assert!(reads_parent.changed());
    assert_eq!(I18N.text(greeting), "مرحبا");
    assert!(CATALOG.missing_chain(2).is_empty());

    // Duplicate load of an already-present locale is a no-op with zero revision bump.
    let (_, reads_after) = rune_core::tracked_reads(|| I18N.text(greeting));
    let rev2 = I18N.locale_revision();
    CATALOG.load_json(1, r#"{"greeting": "ignored"}"#).expect("duplicate load");
    assert_eq!(I18N.locale_revision(), rev2);
    assert!(!reads_after.changed());

    // Untracked accessors must never record reactive dependencies.
    let (_, untracked_reads) = rune_core::tracked_reads(|| {
        let _ = I18N.text_in(2, greeting);
        let _ = I18N.locale_untracked();
        let _ = I18N.locale_revision();
        let _ = I18N.locale_token();
        let _ = CATALOG.revision();
        let _ = CATALOG.token();
    });
    I18N.set_locale(0);
    assert!(!untracked_reads.changed());
}

#[test]
fn load_blob_owned_validates_span_length_bounds_and_utf8_boundaries() {
    static KEYS: [&str; 1] = ["word"];
    static LOCALES: [LocaleInfo; 2] = [
        LocaleInfo::new("en", "en", "English", false),
        LocaleInfo::new("ja", "ja", "日本語", false),
    ];
    static EN_SPANS: [[u8; 8]; 1] = [span(0, 4)];
    static MESSAGES: [Messages; 2] = [
        Messages::new("Word", EN_SPANS.as_flattened()),
        Messages::later(),
    ];
    static CATALOG: Catalog = Catalog::new(&KEYS, &[], &[], &LOCALES, &MESSAGES);

    let rev = CATALOG.revision();
    // Wrong span byte length
    assert!(CATALOG.load_blob_owned(1, "日本語".into(), vec![0; 4]).is_err());
    // Out-of-bounds span
    assert!(
        CATALOG
            .load_blob_owned(1, "日本語".into(), span(0, 99).to_vec())
            .is_err()
    );
    // Mid-UTF-8 char boundary (each CJK char is 3 bytes)
    assert!(
        CATALOG
            .load_blob_owned(1, "日本語".into(), span(1, 3).to_vec())
            .is_err()
    );
    assert!(
        CATALOG
            .load_blob_owned(1, "日本語".into(), span(0, 2).to_vec())
            .is_err()
    );
    assert!(!CATALOG.present(1));
    assert_eq!(CATALOG.revision(), rev);

    // Valid UTF-8 boundary span succeeds and bumps revision once.
    CATALOG
        .load_blob_owned(1, "日本語".into(), span(0, "日本語".len() as u32).to_vec())
        .expect("valid blob");
    assert!(CATALOG.present(1));
    assert_eq!(CATALOG.revision(), rev + 1);
}

type PendingCall = (
    &'static Catalog,
    usize,
    Vec<LocaleFetchTarget>,
    LazyCompleter<usize, String>,
);

#[test]
fn locale_loader_fetches_fallback_chain_and_fences_superseded_attempts() {
    static KEYS: [&str; 2] = ["greeting", "local"];
    static LOCALES: [LocaleInfo; 4] = [
        LocaleInfo::new("en", "en", "English", false),
        LocaleInfo::new("ar", "ar", "العربية", true),
        LocaleInfo::new("ar_eg", "ar-EG", "العربية (مصر)", true),
        LocaleInfo::new("fr", "fr", "Français", false),
    ];
    static EN_SPANS: [[u8; 8]; 2] = [span(0, 5), span(5, 5)];
    static MESSAGES: [Messages; 4] = [
        Messages::new("HelloLocal", EN_SPANS.as_flattened()),
        Messages::later_web("i18n/ar.1111222233334444.txt", "i18n/ar.aaaa222233334444.spans"),
        Messages::later_web(
            "i18n/ar_eg.5555666677778888.txt",
            "i18n/ar_eg.bbbb666677778888.spans",
        ),
        Messages::later_web("i18n/fr.9999aaaabbbbcccc.txt", "i18n/fr.ccccaaaabbbbcccc.spans"),
    ];
    static CATALOG: Catalog = Catalog::new(&KEYS, &[], &[], &LOCALES, &MESSAGES);
    static I18N: I18n = I18n::new(&CATALOG);

    let greeting = Key::named(&KEYS, "greeting");
    let local = Key::named(&KEYS, "local");
    let pending: Arc<Mutex<Vec<PendingCall>>> = Arc::new(Mutex::new(Vec::new()));
    let wakes = Arc::new(AtomicUsize::new(0));

    let pending_clone = Arc::clone(&pending);
    let wakes_clone = Arc::clone(&wakes);
    let mut loader = LocaleLoader::new(&I18N)
        .with_base_url("/static/")
        .with_options(LazyOptions::new().with_deadline(Some(Duration::from_secs(10))))
        .with_waker(Arc::new(move || {
            wakes_clone.fetch_add(1, Ordering::Relaxed);
        }))
        .with_fetcher(Arc::new(move |cat, target, reqs, completer| {
            pending_clone
                .lock()
                .unwrap()
                .push((cat, target, reqs, completer));
        }));

    // Request ar-EG: must request BOTH ar-EG and its missing parent ar, keeping active locale `en`.
    let step1 = loader.switch_to(2, 0.0);
    assert!(step1.changed);
    assert!(loader.is_loading());
    assert_eq!(I18N.locale_untracked(), 0);

    let (cat1, target1, reqs1, comp1) = pending.lock().unwrap().remove(0);
    assert_eq!(target1, 2);
    assert_eq!(reqs1.len(), 2);
    assert_eq!(reqs1[0].locale, 2);
    assert_eq!(reqs1[0].text_url, "/static/i18n/ar_eg.5555666677778888.txt");
    assert_eq!(reqs1[1].locale, 1);
    assert_eq!(reqs1[1].spans_url, "/static/i18n/ar.aaaa222233334444.spans");

    // User switches to `fr` before `ar-EG` finishes -> supersedes attempt 1!
    let _ = loader.switch_to(3, 1.0);
    assert!(loader.is_loading());
    assert!(!comp1.is_current());

    // Late completion of attempt 1 must be dropped without waking or flipping to `ar-EG`.
    let wakes_before_stale = wakes.load(Ordering::Relaxed);
    assert!(!comp1.resolve(2));
    assert_eq!(wakes.load(Ordering::Relaxed), wakes_before_stale);
    let _ = loader.poll(1.5);
    assert_eq!(I18N.locale_untracked(), 0);
    assert!(loader.is_loading());

    // Now complete attempt 2 (`fr`).
    let (cat2, target2, reqs2, comp2) = pending.lock().unwrap().remove(0);
    assert_eq!(target2, 3);
    assert_eq!(reqs2.len(), 1);
    cat2.load_json(3, r#"{"greeting": "Bonjour"}"#).expect("load fr");
    assert!(comp2.resolve(3));
    assert!(wakes.load(Ordering::Relaxed) > wakes_before_stale);

    let step2 = loader.poll(2.0);
    assert!(step2.changed);
    assert_eq!(loader.state(), &LazyState::Ready(3));
    assert_eq!(I18N.locale_untracked(), 3);
    assert_eq!(I18N.text(greeting), "Bonjour");

    // Failed fetch on `ar-EG` leaves locale on `fr`, then explicit `retry` succeeds and flips.
    let _ = loader.switch_to(2, 3.0);
    let (_, _, _, comp3) = pending.lock().unwrap().remove(0);
    assert!(comp3.reject("network down".to_owned()));
    let fail_step = loader.poll(3.5);
    assert!(fail_step.changed);
    assert_eq!(loader.error(), Some(&LazyError::Load("network down".to_owned())));
    assert_eq!(I18N.locale_untracked(), 3);

    let retry_step = loader.retry(4.0);
    assert!(retry_step.changed);
    let (cat4, target4, reqs4, comp4) = pending.lock().unwrap().remove(0);
    assert_eq!(target4, 2);
    assert_eq!(reqs4.len(), 2);
    cat4.load_json(1, r#"{"greeting": "مرحبا"}"#).expect("load ar");
    cat4.load_json(2, r#"{"local": "مصري"}"#).expect("load ar-EG");
    assert!(comp4.resolve(2));
    let ready_step = loader.poll(4.5);
    assert!(ready_step.changed);
    assert_eq!(I18N.locale_untracked(), 2);
    assert_eq!(I18N.text(greeting), "مرحبا");
    assert_eq!(I18N.text(local), "مصري");

    // Switching back to already-present `en` flips immediately without invoking fetcher.
    let fast_step = loader.switch_to(0, 5.0);
    assert!(fast_step.changed);
    assert!(pending.lock().unwrap().is_empty());
    assert_eq!(loader.state(), &LazyState::Ready(0));
    assert_eq!(I18N.locale_untracked(), 0);
    let _ = cat1;
}

#[test]
fn locale_loader_rejects_wrong_locale_or_incomplete_fallback_chain() {
    static KEYS: [&str; 2] = ["greeting", "local"];
    static LOCALES: [LocaleInfo; 4] = [
        LocaleInfo::new("en", "en", "English", false),
        LocaleInfo::new("ar", "ar", "العربية", true),
        LocaleInfo::new("ar_eg", "ar-EG", "العربية (مصر)", true),
        LocaleInfo::new("fr", "fr", "Français", false),
    ];
    static EN_SPANS: [[u8; 8]; 2] = [span(0, 5), span(5, 5)];
    static MESSAGES: [Messages; 4] = [
        Messages::new("HelloLocal", EN_SPANS.as_flattened()),
        Messages::later(),
        Messages::later(),
        Messages::later(),
    ];
    static CATALOG: Catalog = Catalog::new(&KEYS, &[], &[], &LOCALES, &MESSAGES);
    static I18N: I18n = I18n::new(&CATALOG);

    let pending: Arc<Mutex<Vec<PendingCall>>> = Arc::new(Mutex::new(Vec::new()));
    let pending_clone = Arc::clone(&pending);
    let mut loader = LocaleLoader::new(&I18N).with_fetcher(Arc::new(move |cat, target, reqs, comp| {
        pending_clone.lock().unwrap().push((cat, target, reqs, comp));
    }));

    // 1. Custom fetcher resolves with the WRONG locale index (`3` instead of requested `2`).
    let _ = loader.switch_to(2, 0.0);
    let (cat, _, _, comp_wrong) = pending.lock().unwrap().remove(0);
    cat.load_json(3, r#"{"greeting": "Bonjour"}"#).expect("load fr");
    assert!(comp_wrong.resolve(3));
    let step_wrong = loader.poll(1.0);
    assert!(step_wrong.changed);
    assert!(loader.is_failed());
    assert_eq!(I18N.locale_untracked(), 0, "wrong resolved locale must not flip I18n");
    assert_eq!(loader.target(), Some(2), "failed load keeps pending target for retry");

    // 2. Retry loads child `ar-EG` (2) but omits parent `ar` (1), then resolves `2`.
    let _ = loader.retry(2.0);
    let (cat2, _, _, comp_partial) = pending.lock().unwrap().remove(0);
    cat2.load_json(2, r#"{"local": "مصري"}"#).expect("load ar-EG only");
    assert!(comp_partial.resolve(2));
    let step_partial = loader.poll(3.0);
    assert!(step_partial.changed);
    assert!(loader.is_failed());
    assert_eq!(
        I18N.locale_untracked(),
        0,
        "missing parent in fallback chain must prevent flipping I18n"
    );

    // 3. Second retry loads the remaining missing parent `ar` (1) and now succeeds cleanly.
    let _ = loader.retry(4.0);
    let (cat3, target3, reqs3, comp_complete) = pending.lock().unwrap().remove(0);
    assert_eq!(target3, 2);
    assert_eq!(reqs3.len(), 1);
    assert_eq!(reqs3[0].locale, 1);
    cat3.load_json(1, r#"{"greeting": "مرحبا"}"#).expect("load ar");
    assert!(comp_complete.resolve(2));
    let step_ok = loader.poll(5.0);
    assert!(step_ok.changed);
    assert_eq!(loader.state(), &LazyState::Ready(2));
    assert_eq!(I18N.locale_untracked(), 2);
}