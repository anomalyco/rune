use super::*;

fn reset() {
    SCENES.with_borrow_mut(|c| *c = Cache::default());
    BUILDS.set(0);
}

fn kept(src: &str, style: &DiagramStyle) -> bool {
    SCENES.with_borrow(|c| c.contains(&Lookup::new(src, style, None, true)))
}

fn none() -> Built {
    (Err(MermaidError::InternalError), None)
}

/// The two lines a stream has finished, and the tokens of a third, longer than the cache.
const HEAD: &str = "flowchart LR\n  A[Start] --> B[Next]\n";
const TOKENS: usize = 40;

fn token(i: usize) -> String {
    format!(" --> N{i}")
}

#[test]
fn a_line_longer_than_the_cache_keeps_the_line_before_and_builds_once_per_token() {
    reset();
    let style = DiagramStyle::neutral(true);
    for end in 1..=HEAD.len() {
        drop(growing(&HEAD[..end], &style, None));
    }
    let checkpoint = HEAD.trim_end();
    assert!(kept(checkpoint, &style));
    let mut src = format!("{HEAD}  B");
    let mut counts = Vec::new();
    for i in 0..TOKENS {
        src.push_str(&token(i));
        let before = BUILDS.get();
        growing(&src, &style, None).unwrap();
        counts.push(BUILDS.get() - before);
        assert!(kept(checkpoint, &style), "token {i} pushed out the line before");
    }
    assert!(counts.iter().all(|&n| n == 1), "each token builds its own string once, held to the line before: {counts:?}");
    // The first line, the second, and the string asked for last: each shorter string of the
    // third line went as the next one replaced it.
    assert_eq!(SCENES.with_borrow(Cache::len), 3);
    assert!(!kept(&src[..src.len() - token(TOKENS - 1).len()], &style), "an outgrown string is dropped");
}

#[test]
fn a_stream_first_seen_lines_in_keeps_the_line_before_for_its_next_token() {
    reset();
    let style = DiagramStyle::neutral(true);
    let mut src = format!("{HEAD}  B");
    growing(&src, &style, None).unwrap();
    assert_eq!(BUILDS.get(), 3, "each line held to the one before");
    for i in 0..TOKENS {
        src.push_str(&token(i));
        let before = BUILDS.get();
        growing(&src, &style, None).unwrap();
        assert_eq!(BUILDS.get() - before, 1, "token {i} rebuilt the lines before it");
    }
}

#[test]
fn a_finished_line_stays_for_the_next_one() {
    reset();
    let style = DiagramStyle::neutral(true);
    growing("flowchart LR\n  A --> B", &style, None).unwrap();
    let before = BUILDS.get();
    growing("flowchart LR\n  A --> B\n", &style, None).unwrap();
    assert_eq!(BUILDS.get(), before, "a newline alone builds nothing");
    growing("flowchart LR\n  A --> B\n  B --> C", &style, None).unwrap();
    assert!(kept("flowchart LR\n  A --> B", &style), "a string a line shorter is not outgrown");
}

#[test]
fn keys_that_hash_alike_keep_their_own_scenes() {
    let style = DiagramStyle::neutral(true);
    let wide = DiagramStyle { max_width: 320.0, ..style };
    let a = Lookup { hash: 7, ..Lookup::new("graph TD\n  A --> B", &style, None, false) };
    let b = Lookup { hash: 7, ..Lookup::new("graph TD\n  C --> D", &style, None, false) };
    let a_wide = Lookup { hash: 7, ..Lookup::new("graph TD\n  A --> B", &wide, None, false) };
    let a_hover = Lookup { hash: 7, ..Lookup::new("graph TD\n  A --> B", &style, Some((Hover::default(), Color::WHITE)), false) };
    let a_growing = Lookup { hash: 7, ..Lookup::new("graph TD\n  A --> B", &style, None, true) };
    let mut c = Cache::default();
    let scene_a = build(a.src, &style, None, None);
    c.insert(&a, scene_a.clone());
    for k in [b, a_wide, a_hover, a_growing] {
        assert!(c.get(&k).is_none(), "{:?} took {:?}'s scene", k.src, a.src);
    }
    let scene_b = build(b.src, &style, None, None);
    c.insert(&b, scene_b.clone());
    let same = |x: &Built, y: &Built| Rc::ptr_eq(x.0.as_ref().unwrap(), y.0.as_ref().unwrap());
    assert!(same(&c.get(&a).unwrap(), &scene_a));
    assert!(same(&c.get(&b).unwrap(), &scene_b));
    assert_eq!(c.len(), 2);
}

#[test]
fn only_the_same_growing_source_on_the_same_line_is_outgrown() {
    let style = DiagramStyle::neutral(true);
    let hover = Some((Hover::default(), Color::WHITE));
    let mut c = Cache::default();
    let short = Lookup::new("graph TD\n  A --> B", &style, None, true);
    let short_hover = Lookup::new("graph TD\n  A --> B", &style, hover, true);
    let short_still = Lookup::new("graph TD\n  A --> B", &style, None, false);
    let line_before = Lookup::new("graph TD", &style, None, true);
    for k in [short, short_hover, short_still, line_before] {
        c.insert(&k, none());
    }
    c.insert(&Lookup::new("graph TD\n  A --> B --> C", &style, None, true), none());
    assert!(!c.contains(&short), "outgrown on its line");
    assert!(c.contains(&short_hover), "another hover's stream");
    assert!(c.contains(&short_still), "a still build is not a stream");
    assert!(c.contains(&line_before), "the line before");
}

#[test]
fn entries_and_bytes_stay_within_their_caps_least_recently_used_first() {
    let style = DiagramStyle::neutral(true);
    let srcs: Vec<String> = (0..CACHE_LEN * 3).map(|i| format!("graph TD\n  N{i}")).collect();
    let epoch = rune::text::font_epoch();
    let key = |i: usize| Lookup::with_epoch(&srcs[i], &style, None, false, epoch);
    let mut c = Cache::default();
    for i in 0..srcs.len() {
        c.insert(&key(i), none());
        // Keep the first one in use.
        assert!(c.get(&key(0)).is_some());
        assert!(c.len() <= CACHE_LEN);
    }
    assert_eq!(c.len(), CACHE_LEN);
    assert!(c.contains(&key(0)), "the one in use stays");
    assert!(!c.contains(&key(1)), "the least recently used goes");
    assert!(c.contains(&key(srcs.len() - 1)));

    let mut c = Cache::default();
    let third = CACHE_BYTES / 3 + 1;
    for i in 0..10 {
        c.insert_sized(&key(i), none(), third);
        assert!(c.bytes() <= CACHE_BYTES, "{} bytes kept", c.bytes());
        assert!(c.len() <= 2);
    }
    // A scene larger than the whole budget is still kept, alone.
    c.insert_sized(&key(20), none(), CACHE_BYTES * 2);
    assert_eq!(c.len(), 1);
    assert_eq!(c.bytes(), CACHE_BYTES * 2);
    c.insert(&key(21), none());
    assert!(c.bytes() <= CACHE_BYTES && c.len() == 1);
}

#[test]
fn rest_keeps_only_what_the_last_commit_used() {
    let style = DiagramStyle::neutral(true);
    let mut c = Cache::default();
    c.insert(&Lookup::new("graph TD", &style, None, false), none());
    // No commit has run on this thread, so nothing was used by one.
    c.rest();
    assert_eq!(c.len(), 0);
    assert_eq!(c.bytes(), 0);
}

#[test]
fn a_cold_multiline_burst_caps_builds_and_caches_the_line_before() {
    reset();
    let style = DiagramStyle::neutral(true);
    let mut src = String::from("flowchart TD\n");
    for i in 0..30 {
        src.push_str(&format!("  N{i}[Node {i}] --> N{}[Node {}]\n", i + 1, i + 1));
    }
    src.push_str("  N30 --> Tail");
    growing(&src, &style, None).unwrap();
    assert_eq!(BUILDS.get(), 2, "cold 32-line burst must only build before + last, never replay all 32 lines");
    // Subsequent tokens arriving on the last line reuse the cached line before and cost 1 build.
    let before = BUILDS.get();
    src.push_str(" --> Extra");
    growing(&src, &style, None).unwrap();
    assert_eq!(BUILDS.get() - before, 1, "subsequent token on last line reuses cached prefix");
}

#[test]
fn newer_font_epoch_replaces_stale_same_source_and_growing_prefix_without_cross_epoch_hits() {
    let style = DiagramStyle::neutral(true);
    let mut c = Cache::default();
    let old_line = Lookup::with_epoch("flowchart LR", &style, None, true, 10);
    let old_prefix = Lookup::with_epoch("flowchart LR\n  A", &style, None, true, 10);
    let new_line = Lookup::with_epoch("flowchart LR", &style, None, true, 11);
    let new_full = Lookup::with_epoch("flowchart LR\n  A --> B", &style, None, true, 11);

    c.insert(&old_line, none());
    c.insert(&old_prefix, none());
    // Lookups stay strictly font_epoch-isolated.
    assert!(c.get(&new_line).is_none());
    // Inserting the newer-epoch entries supersedes both the same-source entry and the outgrown prefix.
    c.insert(&new_line, none());
    c.insert(&new_full, none());
    assert_eq!(c.len(), 2);
    assert!(c.contains(&new_line));
    assert!(c.contains(&new_full));
    assert!(!c.contains(&old_line));
    assert!(!c.contains(&old_prefix));
}

#[test]
fn settled_epoch_allows_unchanged_and_cold_init_only() {
    assert_eq!(settled_epoch(0, 0), Some(0));
    assert_eq!(settled_epoch(5, 5), Some(5));
    assert_eq!(settled_epoch(0, 1), Some(1));
    assert_eq!(settled_epoch(1, 2), None);
    assert_eq!(settled_epoch(0, 2), None);
    assert_eq!(settled_epoch(1 << 63, (1 << 63) + 1), None);
}

#[test]
fn stale_scenes_evict_by_commit_age_on_insert() {
    let _fonts = rune::text::with_families("Inter", "ui-monospace");
    let mut rt = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
    let mut commit = || {
        rt.invalidate();
        rt.frame(0.01);
    };
    let style = DiagramStyle::neutral(true);
    let old_k = Lookup::new("graph TD\n  Old", &style, None, false);
    let warm_k = Lookup::new("graph TD\n  Warm", &style, None, false);
    let bump_k = Lookup::new("graph TD\n  Bump", &style, None, false);
    let fresh_k = Lookup::new("graph TD\n  Fresh", &style, None, false);

    commit();
    let mut c = Cache::default();
    // Stay at or below half budget: stale entries remain warm until pressure passes CACHE_BYTES / 2.
    c.insert_sized(&old_k, none(), CACHE_BYTES / 4);
    c.insert_sized(&warm_k, none(), CACHE_BYTES / 4);
    for step in 0..=STALE_COMMITS {
        commit();
        if step == STALE_COMMITS / 2 {
            assert!(c.get(&warm_k).is_some());
        }
    }
    c.insert_sized(&bump_k, none(), 64);
    assert!(c.contains(&old_k), "below half budget, stale scene is kept");
    assert!(c.bytes() > CACHE_BYTES / 2);

    // Once above half budget, the next insert sweeps entries older than STALE_COMMITS.
    c.insert_sized(&fresh_k, none(), 64);
    assert!(!c.contains(&old_k), "scene unused past STALE_COMMITS is evicted above half budget");
    assert!(c.contains(&warm_k), "recently used scene stays cached");
    assert!(c.contains(&bump_k));
    assert!(c.contains(&fresh_k));
}
