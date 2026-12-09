use super::*;

#[test]
fn a_fresh_module_keeps_nothing_above_its_first_page() {
    assert!(Wasm::new().mem[INPUT..].iter().all(|&b| b == 0));
}

#[test]
fn names_match_ignoring_ascii_case() {
    for (name, l) in Lang::aliases() {
        assert_eq!(
            Lang::from_name(&name.to_ascii_uppercase()),
            Some(l),
            "{name}"
        );
    }
    assert_eq!(Lang::from_name("TypeScript"), Lang::from_name("ts"));
    assert_eq!(Lang::from_name("C++"), Lang::from_name("cpp"));
    assert_eq!(Lang::from_name("TEXT"), Some(Lang::PLAIN));
    for name in ["", "rusty", "rus", "ruſt", "Rust "] {
        assert_eq!(Lang::from_name(name), None, "{name:?}");
    }
}

#[test]
fn highlighter_allocates_lazily_and_shrink_idle_releases_memory() {
    let rust = Lang::from_name("rust").unwrap();
    let mut h = Highlighter::new();
    assert_eq!(h.heap_bytes(), 0, "fresh Highlighter does not allocate eagerly");
    assert!(h.highlight(Lang::PLAIN, "let x = 1;").is_empty());
    assert!(h.highlight(rust, "").is_empty());
    assert_eq!(h.heap_bytes(), 0, "plain and empty inputs keep heap_bytes at zero");

    let small = "fn main() { let x = 42; }\n";
    let small_tokens = h.highlight(rust, small);
    assert!(!small_tokens.is_empty());
    let base = h.heap_bytes();
    assert!(base > 0 && base <= KEEP_PAGES * PAGE, "base heap {base}");

    // A ~100 KiB normal Rust file grows beyond the initial 3-page baseline yet fits within the
    // 2 MiB keep ceiling so active callers reuse the buffer without reallocating every call.
    let line = "let value = compute(alpha, beta) + 1; // comment\n";
    let medium = line.repeat((100 * 1024) / line.len());
    let medium_tokens = h.highlight(rust, &medium);
    assert!(!medium_tokens.is_empty());
    let grown = h.heap_bytes();
    assert!(grown > base, "expected medium file to grow buffer above {base}, got {grown}");
    assert!(grown <= KEEP_PAGES * PAGE, "expected medium file <= 2 MiB keep ceiling, got {grown}");

    // shrink_idle drops the grown linear memory back to zero and is idempotent.
    h.shrink_idle();
    assert_eq!(h.heap_bytes(), 0);
    h.shrink_idle();
    assert_eq!(h.heap_bytes(), 0);

    // Subsequent highlight re-initializes lazily with identical tokens and baseline memory.
    assert_eq!(h.highlight(rust, small), small_tokens);
    assert_eq!(h.heap_bytes(), base);
    assert_eq!(h.highlight(rust, &medium), medium_tokens);
}

#[test]
fn highlighter_releases_memory_above_keep_pages() {
    let rust = Lang::from_name("rust").unwrap();
    let mut h = Highlighter::new();

    // Dense source whose Wasm linear memory exceeds KEEP_PAGES * PAGE (2 MiB).
    let line = "a+b+c+d+e+f+g+h+i+j+k+l+m+n+o+p+\n";
    let huge = line.repeat(12_000);
    let tokens = h.highlight(rust, &huge);
    assert!(!tokens.is_empty());
    assert_eq!(
        h.heap_bytes(),
        0,
        "buffer exceeding KEEP_PAGES ({} MiB) must be released after highlight",
        (KEEP_PAGES * PAGE) >> 20
    );

    let after = h.highlight(rust, "let ok = true;");
    assert!(!after.is_empty());
    assert!(h.heap_bytes() > 0 && h.heap_bytes() <= KEEP_PAGES * PAGE);
}
