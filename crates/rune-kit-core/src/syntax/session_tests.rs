use super::*;
use crate::Kit;

#[test]
fn syntax_session_highlights_past_128_kib_and_merges_adjacent_kinds() {
    let body = "let value = 42;\n".repeat(9_000); // ~144 KiB (> MAX_SOURCE 128 KiB)
    assert!(body.len() > MAX_SOURCE);
    let src = format!("/*\n{body}*/\nfn after() -> usize {{ 1 }}\n");

    // Bounded widget callback adapter keeps its 128 KiB work ceiling.
    let capped = Highlighter::builtin().highlight(Some("rust"), &src);
    assert!(capped.iter().all(|(r, _)| r.end <= MAX_SOURCE));

    // SyntaxSession highlights all the way past 128 KiB with no cutoff.
    let mut session = SyntaxSession::for_path("src/large.rs", &src);
    assert_eq!(session.lang_name(), "rust");
    let lc = session.line_count();
    let tail_line = lc - 2; // `fn after() -> usize { 1 }`
    assert_eq!(session.line_status(tail_line), Some(LineStatus::Pending));

    while !session.is_viewport_ready(tail_line..lc) {
        let _ = session.step(tail_line..lc, StepBudget::new(512, 64 * 1024));
    }
    let hl = session.line_highlights(tail_line).unwrap();
    assert_eq!(hl.status, LineStatus::Ready);
    assert_eq!(hl.revision, 0);
    let line_off = session.line_byte_offset(tail_line).unwrap();
    assert!(
        hl.highlights
            .iter()
            .any(|(r, p)| src[line_off + r.start..line_off + r.end].trim_end() == "fn"
                && *p == Paint::Kind(Syntax::Keyword)),
        "expected `fn` keyword past 128 KiB: {:?}",
        hl.highlights
    );

    // Adjacent runs with identical Syntax kind are merged.
    for pair in hl.highlights.windows(2) {
        assert!(!(pair[0].0.end == pair[1].0.start && pair[0].1 == pair[1].1));
    }

    let kit = Kit::neutral(true);
    let theme = SyntaxTheme::from_kit(&kit);
    let (status, spans) = session.line_spans(tail_line, &theme, 100).unwrap();
    assert_eq!(status, LineStatus::Ready);
    assert_eq!(spans.len(), hl.highlights.len());
    assert!(spans.iter().all(|sp| sp.start >= 100));
}

#[test]
fn syntax_session_auto_fallback_plain_paths_evict_and_long_line_plain() {
    for plain_tag in [None, Some(""), Some("text"), Some("plain"), Some("logs"), Some("raw")] {
        let mut plain = SyntaxSession::new(plain_tag, "hello\nworld");
        assert_eq!(plain.lang_name(), "plain");
        assert!(!plain.is_pending());
        assert_eq!(plain.line_status(0), Some(LineStatus::Plain));
        assert!(plain.line_highlights(0).unwrap().highlights.is_empty());
    }

    // Unrecognized code paths and language tags resolve to `Lang::AUTO` (`"auto"`).
    for auto_path in [
        "rpc.capnp", "src/Main.purs", "src/grammar.jison", "views/page.soy", "src/app.wy",
    ] {
        assert_eq!(lang_for_path(auto_path), Some("auto"), "{auto_path}");
    }
    for (dedicated_path, expected_lang) in [
        ("src/main.blood", "blood"),
        ("SRC/MAIN.BLOOD", "blood"),
        ("package.blood", "blood"),
        ("workspace.blood", "blood"),
        ("templates/home.twig", "twig"),
        ("Templates/HOME.TWIG", "twig"),
        ("src/Module.bsl", "bsl"),
        ("src/Query.1c", "bsl"),
        ("src/Report.sdbl", "sdbl"),
        ("resources/views/home.blade.php", "blade"),
        ("templates/email.jinja", "jinja"),
        ("templates/email.jinja2", "jinja"),
        ("templates/email.j2", "jinja"),
        ("themes/shop.liquid", "liquid"),
        ("views/card.hbs", "handlebars"),
        ("views/card.handlebars", "handlebars"),
        ("views/index.haml", "haml"),
        ("views/index.pug", "pug"),
        ("views/index.erb", "erb"),
        ("views/index.cshtml", "razor"),
        ("views/page.templ", "templ"),
        ("src/kernel.mojo", "python"),
        ("src/main.odin", "odin"),
        ("src/Basic.lean", "lean"),
        ("prisma/schema.prisma", "prisma"),
        ("policy.cue", "cue"),
        ("scripts/build.nu", "nushell"),
        ("src/main.v", "v"),
        ("config.kdl", "kdl"),
        ("scene.ron", "rust"),
        ("wit/world.wit", "wit"),
        ("shaders/blur.wgsl", "wgsl"),
        ("math/solve.jl", "julia"),
        ("contracts/Vault.sol", "solidity"),
        ("refs.bib", "bibtex"),
        ("REFS.BIB", "bibtex"),
        ("refs.bibtex", "bibtex"),
        ("assets/icon.svg", "xml"),
        ("ASSETS/ICON.SVG", "xml"),
        ("schema/feed.xsd", "xml"),
        ("kernels/gemm.cu", "cuda"),
        ("kernels/gemm.cuh", "cuda"),
        ("src/main.c3", "c3"),
        ("build.zig.zon", "zig"),
        ("app/build.gradle", "groovy"),
        ("build.sbt", "scala"),
        ("deps.edn", "clojure"),
        ("include/vec.hxx", "cpp"),
        ("shaders/cull.comp", "glsl"),
        ("shaders/wire.geom", "glsl"),
        ("scenes/main.tscn", "gdresource"),
        ("shaders/fog.gdshaderinc", "gdshader"),
        ("SRC/FOO.RS", "rust"),
        ("SRC/MAIN.PY", "python"),
        ("MAKEFILE", "makefile"),
        ("cmakelists.txt", "cmake"),
        ("app.COMPONENT.TS", "angular-ts"),
    ] {
        assert_eq!(lang_for_path(dedicated_path), Some(expected_lang), "{dedicated_path}");
    }
    // Ambiguous extensions explicitly blanked in `PATHS` fall back to `"auto"` rather than
    // committing to one language from `Lang::from_name`.
    for ambig in ["src/file.m", "scripts/run.pl", "manifests/site.pp", "arch/boot.s"] {
        assert_eq!(lang_for_path(ambig), Some("auto"), "{ambig}");
    }
    for plain_path in [
        "notes.txt", "server.log", "data.csv", "data.tsv", "Cargo.lock", ".env", ".env.local",
        ".ENV.PRODUCTION", "app.env", "app.ini", "app.cfg", "app.conf", ".gitignore", "LICENSE",
        "LICENSE.MIT", "LICENSE.Apache-2.0", "license.bsd", "COPYING.LESSER", "copying.gpl3",
        "README", "AUTHORS", "CHANGELOG", "CODEOWNERS", "src/foo.rs~", "MAIN.PY~", "Makefile~",
        "figure.ps", "FIGURE.PS", "movie.srt", "captions.vtt", "mail.eml", "archive.mbox",
        "docs/guide.adoc", "docs/guide.asciidoc", "notes/todo.org", "docs/index.rst",
    ] {
        assert_eq!(lang_for_path(plain_path), None, "{plain_path}");
    }

    let mut auto_sess = SyntaxSession::for_path(
        "rpc.capnp",
        "@derive(Debug)\npub fn greet<'a>(s: &'a str) -> Option<u32> { Some(0x2A) }\n",
    );
    assert_eq!(auto_sess.lang_name(), "auto");
    auto_sess.flush();
    let al0 = auto_sess.line_highlights(0).unwrap();
    let al1 = auto_sess.line_highlights(1).unwrap();
    assert_eq!(al0.status, LineStatus::Ready);
    assert_eq!(al0.highlights[0], (0..7, Paint::Kind(Syntax::Attribute)));
    assert!(al1.highlights.iter().any(|(_, p)| *p == Paint::Kind(Syntax::Keyword)));
    assert!(al1.highlights.iter().any(|(_, p)| *p == Paint::Kind(Syntax::Function)));
    assert!(al1.highlights.iter().any(|(_, p)| *p == Paint::Kind(Syntax::Type)));
    assert!(al1.highlights.iter().any(|(_, p)| *p == Paint::Kind(Syntax::Number)));

    let mut blood = SyntaxSession::for_path(
        "src/main.blood",
        "@derive(Debug)\npub fn greet(s: str) -> Option<u32> { .Some(0x2A) }\n",
    );
    assert_eq!(blood.lang_name(), "blood");
    assert_eq!(blood.stamp().lexer_digest, crate::syntax::LEXER_DIGEST);
    blood.flush();
    let l0 = blood.line_highlights(0).unwrap();
    let l1 = blood.line_highlights(1).unwrap();
    assert_eq!(l0.status, LineStatus::Ready);
    assert_eq!(l0.highlights[0], (0..7, Paint::Kind(Syntax::Attribute)));
    assert!(l1.highlights.iter().any(|(_, p)| *p == Paint::Kind(Syntax::Keyword)));
    assert!(l1.highlights.iter().any(|(_, p)| *p == Paint::Kind(Syntax::Function)));
    assert!(l1.highlights.iter().any(|(_, p)| *p == Paint::Kind(Syntax::Type)));
    assert!(l1.highlights.iter().any(|(_, p)| *p == Paint::Kind(Syntax::Number)));
    for pair in super::paths::non_code_extensions().windows(2) {
        assert!(pair[0] < pair[1], "NON_CODE_EXTENSIONS out of order: {:?} >= {:?}", pair[0], pair[1]);
    }
    {
        use crate::diff::{DiffState, FileDiff, LineRef, Side};
        let blood_diff = DiffState::new(vec![FileDiff::from_texts(
            "src/effect.blood",
            "",
            "pub fn greet(x: u32) -> bool { true }\n",
        )]);
        assert!(!blood_diff.line_highlights(0, LineRef::new(Side::New, 1), "pub fn greet(x: u32) -> bool { true }").runs.is_empty());

        let plain_diff = DiffState::new(vec![FileDiff::from_texts(
            "docs/notes.txt",
            "",
            "pub fn greet(x: u32) -> bool { true }\n",
        )]);
        assert!(plain_diff.line_highlights(0, LineRef::new(Side::New, 1), "pub fn greet(x: u32) -> bool { true }").runs.is_empty());
    }

    let long_src = format!("let x = {}0; /* open\nstill */ let y = 1;\n", "1 + ".repeat(200));
    let mut s =
        SyntaxSession::with_config(Some("rust"), &long_src, SessionConfig::new().with_max_line_bytes(Some(128)));
    s.flush();
    assert_eq!(s.line_status(0), Some(LineStatus::Plain));
    let l1 = s.line_highlights(1).unwrap();
    assert_eq!(l1.status, LineStatus::Ready);
    // Highlights folds the trailing space after `*/` into the comment run.
    assert_eq!(l1.highlights[0], (0..9, Paint::Kind(Syntax::Comment)));
    assert_eq!(l1.highlights[1], (9..13, Paint::Kind(Syntax::Keyword)));

    assert!(s.memory_bytes() > 0);
    s.evict();
    assert!(s.is_evicted());
    assert_eq!(s.memory_bytes(), 0);
}

#[test]
fn syntax_session_for_path_highlights_bib_files_as_bibtex() {
    let src = "@article{demo,\n  author = {Kim},\n  title = {Test},\n  year = {2026}\n}";
    assert_eq!(lang_for_path("refs.bib"), Some("bibtex"));
    assert_eq!(lang_for_path("refs.BIB"), Some("bibtex"));
    assert_eq!(lang_for_path("dir\\refs.bib"), Some("bibtex"));
    assert_eq!(lang_for_path("refs.bibtex"), Some("bibtex"));
    assert_eq!(lang_for_path("refs.bib~"), None);
    assert_eq!(lang_for_path(".bib"), None);

    let mut by_path = SyntaxSession::for_path("refs.bib", src);
    let mut by_alias = SyntaxSession::new(Some("bib"), src);
    let mut by_name = SyntaxSession::new(Some("bibtex"), src);
    assert_eq!(by_path.lang_name(), "bibtex");
    assert_eq!(by_alias.lang_name(), "bibtex");
    assert_eq!(by_name.lang_name(), "bibtex");
    by_path.flush();
    by_alias.flush();
    by_name.flush();

    let mut total_spans = 0usize;
    for line in 0..src.lines().count() {
        let p = by_path.line_highlights(line).unwrap();
        let a = by_alias.line_highlights(line).unwrap();
        let n = by_name.line_highlights(line).unwrap();
        assert_eq!(p.status, LineStatus::Ready);
        assert_eq!(p.highlights, a.highlights, "line {line} differs from `bib` alias");
        assert_eq!(p.highlights, n.highlights, "line {line} differs from `bibtex` name");
        total_spans += p.highlights.len();
    }
    assert!(total_spans > 0, "expected non-empty BibTeX highlight spans");

    {
        use crate::diff::{DiffState, FileDiff, LineRef, Side};
        let bib_diff = DiffState::new(vec![FileDiff::from_texts("refs.bib", "", src)]);
        assert!(
            !bib_diff
                .line_highlights(0, LineRef::new(Side::New, 1), "@article{demo,")
                .runs
                .is_empty()
        );
    }
}

#[test]
fn syntax_session_disabled_imba_and_marko_stay_plain_and_finish() {
    for (path, src) in [("src/app.imba", "<[----"), ("src/components/card.marko", "<a ==\x0c")] {
        let mut s = SyntaxSession::for_path(path, src);
        assert_eq!(s.lang_name(), "plain", "{path}");
        s.flush();
    }
    for (lang, src) in [
        ("markdown", "```imba\n<[----\n```\n"),
        ("markdown", "```marko\n<a ==\x0c\n```\n"),
        ("mdx", "```imba\n<[----\n```\n"),
        ("mdx", "```marko\n<a ==\x0c\n```\n"),
    ] {
        let mut s = SyntaxSession::new(Some(lang), src);
        assert_eq!(s.lang_name(), lang);
        s.flush();
        let _ = Highlighter::builtin().highlight(Some(lang), src);
    }
}

#[test]
fn syntax_session_pool_enforces_entry_and_byte_budgets_in_lru_order() {
    let mut pool = SyntaxSessionPool::new(2, 16 << 20);
    pool.open("a.rs", Some("rust"), "fn a() {}\n").flush();
    pool.open("b.rs", Some("rust"), "fn b() {}\n").flush();
    // Touch a.rs so b.rs becomes LRU.
    assert!(pool.get_mut(&"a.rs").is_some());
    pool.open("c.rs", Some("rust"), "fn c() {}\n").flush();
    assert_eq!(pool.len(), 2);
    assert!(pool.get_mut(&"b.rs").is_none());
    assert!(pool.get_mut(&"a.rs").is_some());
    assert!(pool.get_mut(&"c.rs").is_some());

    // Tight byte budget evicts older entries while keeping the MRU active session.
    let mut tight = SyntaxSessionPool::new(8, 1);
    tight.open("one.rs", Some("rust"), "let x = 1;\n");
    tight.open("two.rs", Some("rust"), "let y = 2;\n");
    assert_eq!(tight.len(), 1);
    assert!(tight.get_mut(&"two.rs").is_some());
    assert_eq!(tight.evict_oldest(), Some("two.rs"));
    assert!(tight.is_empty());
    assert_eq!(tight.total_bytes(), 0);
}

#[test]
fn syntax_session_preserves_stale_pending_highlights_and_shrinks_scratch() {
    let mut s = SyntaxSession::new(Some("rust"), "let a = 1;\nlet b = 2;\n");
    // Fresh session before stepping has no stale highlights yet.
    let fresh_l1 = s.line_highlights(1).unwrap();
    assert_eq!(fresh_l1.status, LineStatus::Pending);
    assert!(fresh_l1.highlights.is_empty());

    s.flush();
    let ready_l1 = s.line_highlights(1).unwrap();
    assert_eq!(ready_l1.status, LineStatus::Ready);
    assert!(!ready_l1.highlights.is_empty());

    // Editing line 0 keeps line 1's previous mapped highlights while reporting Pending.
    s.apply_byte_edit(0..0, "/* ").unwrap();
    let pending_l1 = s.line_highlights(1).unwrap();
    assert_eq!(pending_l1.status, LineStatus::Pending);
    assert_eq!(pending_l1.highlights, ready_l1.highlights);

    // Scratch buffer shrinks via hysteresis after highlighting a very token-dense line then a tiny one.
    let dense = format!("let x = {}0;\nlet y = 1;\n", "1 + ".repeat(6_000));
    let mut hs = SyntaxSession::with_config(Some("rust"), &dense, SessionConfig::new().with_max_line_bytes(None));
    hs.flush();
    let mut out = Vec::new();
    let _ = hs.line_highlights_into(0, &mut out);
    let peak_bytes = hs.memory_bytes();
    let _ = hs.line_highlights_into(1, &mut out);
    assert!(
        hs.memory_bytes() < peak_bytes,
        "expected scratch hysteresis to shrink below peak {peak_bytes}, got {}",
        hs.memory_bytes()
    );
}

#[test]
fn syntax_session_pool_evicts_after_session_growth_and_supports_hard_cap() {
    // Allow two small sessions (~384 KiB each), then grow one past the combined budget.
    let sample = SyntaxSession::new(Some("rust"), "let a = 1;\n");
    let one_bytes = sample.memory_bytes();
    let mut pool = SyntaxSessionPool::new(4, one_bytes.saturating_mul(2) + 64 * 1024);
    pool.open("old.rs", Some("rust"), "let a = 1;\n");
    pool.open("grow.rs", Some("rust"), "let b = 2;\n");
    assert_eq!(pool.len(), 2);

    let big = "let value = 123456;\n".repeat(12_000);
    pool.with_session(&"grow.rs", |s| {
        s.apply_byte_edit(0..0, &big).unwrap();
    })
    .unwrap();
    assert_eq!(pool.len(), 1, "with_session must evict LRU when MRU grows past max_bytes");
    assert!(pool.get_mut(&"grow.rs").is_some());

    // Strict hard cap drops even a lone oversized session.
    assert_eq!(pool.evict_over_budget(), 1);
    assert!(pool.is_empty());
}

fn assert_gauge(gauge: &procwatch::Gauge, expected: usize) {
    if procwatch::gauges_enabled() {
        assert_eq!(gauge.get(), expected as i64);
    }
}

#[test]
fn syntax_session_pool_peek_and_iter_do_not_change_lru_order() {
    let mut pool = SyntaxSessionPool::new(3, 16 << 20);
    let mut evicted = Vec::new();
    for (k, src) in [("a.rs", "fn a() {}\n"), ("b.rs", "fn b() {}\n"), ("c.rs", "fn c() {}\n")] {
        assert_eq!(pool.put_session(k, SyntaxSession::new(Some("rust"), src), &mut evicted), 0);
    }
    assert!(evicted.is_empty());
    assert_eq!(pool.keys().copied().collect::<Vec<_>>(), vec!["a.rs", "b.rs", "c.rs"]);
    assert_eq!(pool.oldest_key(), Some(&"a.rs"));
    assert!(pool.contains(&"a.rs"));
    assert!(!pool.contains(&"missing.rs"));

    // Read-only peek, mutable peek, and both iterators leave LRU order intact.
    assert_eq!(pool.peek(&"a.rs").unwrap().lang_name(), "rust");
    pool.peek_mut(&"a.rs").unwrap().flush();
    assert_eq!(pool.iter().map(|(&k, _)| k).collect::<Vec<_>>(), vec!["a.rs", "b.rs", "c.rs"]);
    for (_, s) in pool.iter_mut() {
        s.shrink_scratch();
    }
    assert_eq!(pool.keys().copied().collect::<Vec<_>>(), vec!["a.rs", "b.rs", "c.rs"]);
    assert_eq!(pool.oldest_key(), Some(&"a.rs"));

    // Inserting a 4th session evicts a.rs (still LRU), not b.rs.
    assert_eq!(pool.put_session("d.rs", SyntaxSession::new(Some("rust"), "fn d() {}\n"), &mut evicted), 1);
    assert_eq!(evicted.iter().map(|(k, _)| *k).collect::<Vec<_>>(), vec!["a.rs"]);
    assert_eq!(pool.keys().copied().collect::<Vec<_>>(), vec!["b.rs", "c.rs", "d.rs"]);
    evicted.clear();

    // Promoting b.rs via with_session_into moves it to MRU so c.rs becomes the next eviction.
    let lang = pool.with_session_into(&"b.rs", &mut evicted, |s| s.lang_name());
    assert_eq!(lang, Some("rust"));
    assert!(evicted.is_empty());
    assert_eq!(pool.keys().copied().collect::<Vec<_>>(), vec!["c.rs", "d.rs", "b.rs"]);

    assert_eq!(pool.put_session("e.rs", SyntaxSession::new(Some("rust"), "fn e() {}\n"), &mut evicted), 1);
    assert_eq!(evicted.iter().map(|(k, _)| *k).collect::<Vec<_>>(), vec!["c.rs"]);
    assert_eq!(pool.keys().copied().collect::<Vec<_>>(), vec!["d.rs", "b.rs", "e.rs"]);
}

#[test]
fn syntax_session_pool_take_and_put_preserve_bytes_and_gauge_including_dropped_checkout() {
    static GAUGE: procwatch::Gauge = procwatch::Gauge::heap("test.kit.syntax.pool_checkout");
    assert_gauge(&GAUGE, 0);

    let mut pool = SyntaxSessionPool::new(4, 16 << 20);
    let mut evicted = Vec::new();
    let sa = SyntaxSession::with_test_gauge(Some("rust"), "let a = 1;\n", &GAUGE);
    let sb = SyntaxSession::with_test_gauge(Some("rust"), "let b = 2;\n", &GAUGE);
    let a_bytes = sa.memory_bytes();
    let b_bytes = sb.memory_bytes();
    assert!(a_bytes > 0 && b_bytes > 0);

    pool.put_session("a.rs", sa, &mut evicted);
    pool.put_session("b.rs", sb, &mut evicted);
    assert_eq!(pool.total_bytes(), a_bytes + b_bytes);
    assert_gauge(&GAUGE, a_bytes + b_bytes);
    assert!(pool.take_session(&"absent.rs").is_none());

    // Check out a.rs for off-lock mutation: pool.total_bytes drops it immediately while the
    // checked-out session keeps its own procwatch::Lease alive.
    let mut checked_out = pool.take_session(&"a.rs").unwrap();
    assert_eq!(pool.len(), 1);
    assert!(!pool.contains(&"a.rs"));
    assert_eq!(pool.total_bytes(), b_bytes);
    assert_gauge(&GAUGE, a_bytes + b_bytes);

    let extra = "let grown = 999;\n".repeat(4_000);
    checked_out.apply_byte_edit(0..0, &extra).unwrap();
    checked_out.flush();
    let a_grown = checked_out.memory_bytes();
    assert_eq!(checked_out.leased_bytes(), a_grown);
    assert_eq!(pool.total_bytes(), b_bytes);
    assert_gauge(&GAUGE, a_grown + b_bytes);

    // Committing back must promote to MRU with zero double-count.
    assert_eq!(pool.put_session("a.rs", checked_out, &mut evicted), 0);
    assert_eq!(pool.keys().copied().collect::<Vec<_>>(), vec!["b.rs", "a.rs"]);
    assert_eq!(pool.total_bytes(), a_grown + b_bytes);
    assert_gauge(&GAUGE, a_grown + b_bytes);

    // Dropping a checked-out session without put_session (e.g. worker unwind) never underflows.
    let abandoned = pool.take_session(&"b.rs").unwrap();
    assert_eq!(pool.total_bytes(), a_grown);
    assert_gauge(&GAUGE, a_grown + b_bytes);
    let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _held = abandoned;
        panic!("simulated worker unwind");
    }));
    assert!(unwind.is_err());
    assert_eq!(pool.len(), 1);
    assert_eq!(pool.total_bytes(), a_grown);
    assert_gauge(&GAUGE, a_grown);

    // clear_into transfers ownership without dropping inline; gauge returns to 0 on drop.
    assert_eq!(pool.clear_into(&mut evicted), 1);
    assert!(pool.is_empty());
    assert_eq!(pool.total_bytes(), 0);
    assert_eq!(pool.capacity(), 0);
    assert_gauge(&GAUGE, a_grown);
    drop(evicted);
    assert_gauge(&GAUGE, 0);
}

#[test]
fn syntax_session_pool_put_and_with_session_into_collect_evicted_and_lone_oversized() {
    static GAUGE: procwatch::Gauge = procwatch::Gauge::heap("test.kit.syntax.pool_evict");
    assert_gauge(&GAUGE, 0);

    // Replacing an existing key moves the old session into `evicted` first without dropping inline.
    let mut pool = SyntaxSessionPool::new(8, 16 << 20);
    let mut evicted = Vec::new();
    let s1 = SyntaxSession::with_test_gauge(Some("rust"), "let v = 1;\n", &GAUGE);
    let s1_bytes = s1.memory_bytes();
    let s2 = SyntaxSession::with_test_gauge(Some("rust"), "let v = 2;\n", &GAUGE);
    let s2_bytes = s2.memory_bytes();
    pool.put_session(0usize, s1, &mut evicted);
    assert_eq!(pool.put_session(0usize, s2, &mut evicted), 1);
    assert_eq!(evicted.len(), 1);
    assert_eq!(evicted[0].0, 0usize);
    assert_gauge(&GAUGE, s1_bytes + s2_bytes);
    evicted.clear();
    assert_gauge(&GAUGE, s2_bytes);

    // Filling to max_sessions and inserting beyond does not grow backing capacity past cap.
    for i in 1..8usize {
        pool.put_session(i, SyntaxSession::with_test_gauge(None, "plain", &GAUGE), &mut evicted);
    }
    assert_eq!(pool.len(), 8);
    let cap_at_full = pool.capacity();
    assert_eq!(cap_at_full, 8);
    for i in 8..12usize {
        assert_eq!(pool.put_session(i, SyntaxSession::with_test_gauge(None, "plain", &GAUGE), &mut evicted), 1);
    }
    assert_eq!(pool.capacity(), cap_at_full);
    assert_eq!(evicted.iter().map(|(k, _)| *k).collect::<Vec<_>>(), vec![0, 1, 2, 3]);
    evicted.clear();
    pool.clear_into(&mut evicted);
    evicted.clear();
    assert_gauge(&GAUGE, 0);

    // Tight byte budget: inserting a new session evicts a lone oversized resident session into
    // `evicted` before insertion without dropping inline; hard cap evicts the lone oversized tail.
    let plain = SyntaxSession::with_test_gauge(None, "plain\n", &GAUGE);
    let plain_bytes = plain.memory_bytes();
    let lone = SyntaxSession::with_test_gauge(Some("rust"), "let big = 1;\n", &GAUGE);
    let lone_bytes = lone.memory_bytes();
    assert!(lone_bytes > plain_bytes);
    let mut tight = SyntaxSessionPool::new(8, plain_bytes);
    let mut evicted = Vec::new();
    assert_eq!(tight.put_session("lone.rs", lone, &mut evicted), 0);
    assert_eq!(tight.len(), 1);
    assert!(evicted.is_empty());

    assert_eq!(tight.put_session("small.rs", plain, &mut evicted), 1);
    assert_eq!(evicted.iter().map(|(k, _)| *k).collect::<Vec<_>>(), vec!["lone.rs"]);
    assert_eq!(tight.keys().copied().collect::<Vec<_>>(), vec!["small.rs"]);
    assert_eq!(tight.total_bytes(), plain_bytes);
    assert_gauge(&GAUGE, lone_bytes + plain_bytes);
    evicted.clear();
    assert_gauge(&GAUGE, plain_bytes);

    let over = SyntaxSession::with_test_gauge(Some("rust"), "let over = 2;\n", &GAUGE);
    let over_bytes = over.memory_bytes();
    assert_eq!(tight.put_session("over.rs", over, &mut evicted), 1);
    assert_eq!(evicted.iter().map(|(k, _)| *k).collect::<Vec<_>>(), vec!["small.rs"]);
    evicted.clear();
    assert_eq!(tight.drain_evicted(&mut evicted), 0, "soft drain retains lone active MRU");
    assert_eq!(tight.evict_over_budget_into(&mut evicted), 1);
    assert!(tight.is_empty());
    assert_eq!(evicted.iter().map(|(k, _)| *k).collect::<Vec<_>>(), vec!["over.rs"]);
    assert_gauge(&GAUGE, over_bytes);
    evicted.clear();
    assert_gauge(&GAUGE, 0);

    // Growth inside with_session_into and peek_mut + drain_evicted collects evicted entries off-lock.
    let sample = SyntaxSession::with_test_gauge(Some("rust"), "let x = 1;\n", &GAUGE);
    let one = sample.memory_bytes();
    drop(sample);
    let mut bounded = SyntaxSessionPool::new(4, one.saturating_mul(2) + 64 * 1024);
    bounded.put_session("lru.rs", SyntaxSession::with_test_gauge(Some("rust"), "let a = 1;\n", &GAUGE), &mut evicted);
    bounded.put_session("mru.rs", SyntaxSession::with_test_gauge(Some("rust"), "let b = 2;\n", &GAUGE), &mut evicted);
    let big = "let value = 123456;\n".repeat(12_000);
    bounded.with_session_into(&"mru.rs", &mut evicted, |s| s.apply_byte_edit(0..0, &big).unwrap()).unwrap();
    assert_eq!(evicted.iter().map(|(k, _)| *k).collect::<Vec<_>>(), vec!["lru.rs"]);
    let grown = bounded.total_bytes();
    assert_gauge(&GAUGE, grown + one);
    evicted.clear();
    bounded.clear_into(&mut evicted);
    evicted.clear();

    // Growing the unpromoted LRU via peek_mut + drain_evicted evicts that LRU, preserving MRU.
    bounded.put_session("quiet.rs", SyntaxSession::with_test_gauge(Some("rust"), "let a = 1;\n", &GAUGE), &mut evicted);
    bounded.put_session("keep.rs", SyntaxSession::with_test_gauge(Some("rust"), "let b = 2;\n", &GAUGE), &mut evicted);
    bounded.peek_mut(&"quiet.rs").unwrap().apply_byte_edit(0..0, &big).unwrap();
    assert_eq!(bounded.drain_evicted(&mut evicted), 1);
    assert_eq!(evicted.iter().map(|(k, _)| *k).collect::<Vec<_>>(), vec!["quiet.rs"]);
    assert_eq!(bounded.keys().copied().collect::<Vec<_>>(), vec!["keep.rs"]);
    evicted.clear();
    bounded.clear_into(&mut evicted);
    evicted.clear();
    assert_gauge(&GAUGE, 0);
}

#[test]
fn syntax_session_pool_remove_matching_pop_oldest_and_compact_capacity() {
    static GAUGE: procwatch::Gauge = procwatch::Gauge::heap("test.kit.syntax.pool_sweep");
    assert_gauge(&GAUGE, 0);

    let mut pool = SyntaxSessionPool::new(16, 16 << 20);
    let mut evicted = Vec::new();
    let keys = [(1u64, 0u8), (2, 0), (1, 1), (3, 0), (2, 1)];
    for k in keys {
        pool.put_session(k, SyntaxSession::with_test_gauge(Some("rust"), "let k = 1;\n", &GAUGE), &mut evicted);
    }
    let all_bytes = pool.total_bytes();
    assert_gauge(&GAUGE, all_bytes);

    assert_eq!(pool.remove_matching_into(|&(doc, _)| doc == 2, &mut evicted), 2);
    assert_eq!(evicted.iter().map(|(k, _)| *k).collect::<Vec<_>>(), vec![(2, 0), (2, 1)]);
    assert_eq!(pool.keys().copied().collect::<Vec<_>>(), vec![(1, 0), (1, 1), (3, 0)]);
    // Removed sessions stay alive inside `evicted` until caller drops them.
    assert_gauge(&GAUGE, all_bytes);
    evicted.clear();
    assert_gauge(&GAUGE, pool.total_bytes());

    let (oldest_k, oldest_s) = pool.pop_oldest().unwrap();
    assert_eq!(oldest_k, (1, 0));
    assert_eq!(pool.keys().copied().collect::<Vec<_>>(), vec![(1, 1), (3, 0)]);
    assert_gauge(&GAUGE, pool.total_bytes() + oldest_s.memory_bytes());
    drop(oldest_s);
    assert_gauge(&GAUGE, pool.total_bytes());

    // Capacity hysteresis shrinks after draining from peak 16 down to 1, and to 0 when empty.
    for i in 10..24u64 {
        pool.put_session((i, 0), SyntaxSession::with_test_gauge(None, "", &GAUGE), &mut evicted);
    }
    assert!(pool.capacity() >= 16);
    pool.remove_matching_into(|&(doc, _)| doc != 3, &mut evicted);
    evicted.clear();
    assert_eq!(pool.len(), 1);
    pool.compact_capacity();
    let shrunk = pool.capacity();
    assert!(shrunk < 16, "expected capacity to shrink below 16, got {shrunk}");
    pool.compact_capacity();
    assert_eq!(pool.capacity(), shrunk, "compact_capacity must be idempotent within hysteresis");

    assert_eq!(pool.clear_into(&mut evicted), 1);
    assert_eq!(pool.capacity(), 0);
    assert!(pool.pop_oldest().is_none());
    evicted.clear();
    assert_gauge(&GAUGE, 0);

    // Default SyntaxSession reports directly on the shared `rune.kit.syntax` gauge.
    let live = SyntaxSession::new(Some("rust"), "fn main() {}\n");
    assert_eq!(live.leased_bytes(), live.memory_bytes());
    if procwatch::gauges_enabled() {
        assert!(SYNTAX_GAUGE.get() >= live.memory_bytes() as i64);
    }
}

#[test]
fn syntax_session_pool_trim_unused_shrinks_scratch_and_capacity_while_keeping_sessions_warm() {
    static GAUGE: procwatch::Gauge = procwatch::Gauge::heap("test.kit.syntax.pool_trim_unused");
    assert_gauge(&GAUGE, 0);

    let mut pool = SyntaxSessionPool::new(16, 16 << 20);
    let mut evicted = Vec::new();
    let long_line = format!("let x = {};\n", "a + ".repeat(400));
    let mut main_session = SyntaxSession::with_test_gauge(Some("rust"), &long_line, &GAUGE);
    main_session.flush();
    assert!(main_session.line_highlights(0).is_some());
    let bytes_with_scratch = main_session.memory_bytes();
    pool.put_session(0u64, main_session, &mut evicted);
    for i in 1..15u64 {
        pool.put_session(i, SyntaxSession::with_test_gauge(None, "", &GAUGE), &mut evicted);
    }
    assert!(pool.capacity() >= 15);
    pool.remove_matching_into(|&k| k != 0, &mut evicted);
    evicted.clear();
    assert_eq!(pool.len(), 1);

    pool.trim_unused();
    assert!(pool.capacity() < 15, "trim_unused must compact pool backing capacity");
    let after = pool.peek(&0).expect("active session stays warm");
    assert!(
        after.memory_bytes() < bytes_with_scratch,
        "trim_unused must release raw-token scratch (before={bytes_with_scratch}, after={})",
        after.memory_bytes()
    );
    assert_gauge(&GAUGE, pool.total_bytes());
    pool.clear();
    assert_gauge(&GAUGE, 0);
}

#[test]
fn syntax_session_pool_trim_unused_freezes_non_mru_while_active_switches_stay_warm() {
    static GAUGE: procwatch::Gauge = procwatch::Gauge::heap("test.kit.syntax.pool_freeze");
    assert_gauge(&GAUGE, 0);

    let mut src_a = String::new();
    let mut src_b = String::new();
    let mut src_c = String::new();
    for i in 0..32 {
        src_a.push_str(&format!("fn alpha_{i}(x: usize) -> usize {{ x + {i} }}\n"));
        src_b.push_str(&format!("fn beta_{i}(x: usize) -> usize {{ x * {i} }}\n"));
        src_c.push_str(&format!("fn gamma_{i}(x: usize) -> usize {{ x ^ {i} }}\n"));
    }

    let mut pool = SyntaxSessionPool::new(4, 16 << 20);
    let mut evicted = Vec::new();

    let mut sa = SyntaxSession::with_test_gauge(Some("rust"), &src_a, &GAUGE);
    sa.flush();
    let want_a0 = sa.line_highlights(0).unwrap();
    let live_a_bytes = sa.memory_bytes();
    pool.put_session("a.rs", sa, &mut evicted);
    assert!(!pool.peek(&"a.rs").unwrap().is_compact(), "MRU session stays warm in Engine::Live");
    assert_gauge(&GAUGE, pool.total_bytes());

    // Active dual-pane switches (`put_session` / `get_mut` / `enforce_budget`) keep both sessions
    // warm so split diffs and dual editors never freeze/re-hydrate on every keystroke.
    let mut sb = SyntaxSession::with_test_gauge(Some("rust"), &src_b, &GAUGE);
    sb.flush();
    let live_b_bytes = sb.memory_bytes();
    pool.put_session("b.rs", sb, &mut evicted);
    assert!(evicted.is_empty());
    assert!(!pool.peek(&"a.rs").unwrap().is_compact());
    assert!(!pool.peek(&"b.rs").unwrap().is_compact());
    assert!(pool.get_mut(&"a.rs").is_some());
    assert!(pool.get_mut(&"b.rs").is_some());
    assert!(!pool.peek(&"a.rs").unwrap().is_compact());
    assert!(!pool.peek(&"b.rs").unwrap().is_compact());
    assert_gauge(&GAUGE, pool.total_bytes());

    // Adding an unsettled c.rs keeps c.rs pending; trim_unused freezes settled non-MRU sessions
    // (a.rs, b.rs) while keeping MRU c.rs warm and syncing GAUGE.
    let sc = SyntaxSession::with_test_gauge(Some("rust"), &src_c, &GAUGE);
    pool.put_session("c.rs", sc, &mut evicted);
    pool.trim_unused();
    let frozen_a = pool.peek(&"a.rs").unwrap();
    let frozen_b = pool.peek(&"b.rs").unwrap();
    assert!(frozen_a.is_compact(), "trim_unused must freeze settled non-MRU a.rs");
    assert!(frozen_b.is_compact(), "trim_unused must freeze settled non-MRU b.rs");
    assert!(frozen_a.memory_bytes() * 5 < live_a_bytes);
    assert!(frozen_b.memory_bytes() * 5 < live_b_bytes);
    assert!(!pool.peek(&"c.rs").unwrap().is_compact(), "trim_unused keeps MRU session warm");
    assert_gauge(&GAUGE, pool.total_bytes());

    // Reading a frozen session returns identical highlights; editing transparently re-hydrates
    // without freezing other live sessions until the next trim_unused tick.
    assert_eq!(pool.peek_mut(&"a.rs").unwrap().line_highlights(0).unwrap(), want_a0);
    assert!(pool.peek(&"a.rs").unwrap().is_compact());
    pool.peek_mut(&"c.rs").unwrap().flush();
    let live_c_bytes = pool.peek(&"c.rs").unwrap().memory_bytes();
    pool.with_session(&"a.rs", |s| {
        s.apply_byte_edit(0..2, "pub fn").unwrap();
        s.flush();
    })
    .unwrap();
    assert!(!pool.peek(&"a.rs").unwrap().is_compact(), "edited session re-hydrates to Engine::Live");
    assert!(!pool.peek(&"c.rs").unwrap().is_compact(), "with_session does not freeze demoted c.rs");
    assert_gauge(&GAUGE, pool.total_bytes());

    pool.trim_unused();
    assert!(pool.peek(&"c.rs").unwrap().is_compact(), "trim_unused freezes demoted settled c.rs");
    assert!(pool.peek(&"c.rs").unwrap().memory_bytes() * 5 < live_c_bytes);
    assert!(!pool.peek(&"a.rs").unwrap().is_compact(), "trim_unused keeps MRU a.rs warm");
    assert_gauge(&GAUGE, pool.total_bytes());

    pool.clear();
    assert_gauge(&GAUGE, 0);
}
