use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::{DISABLED_LANG_IDS, INPUT, Lang, langs, push_runs_bytes, rt, wasmi_host};

fn run_wasmi_tokens(
    wasm: &mut wasmi_host::Wasm,
    lang_name: &str,
    src: &str,
) -> Vec<(String, &'static str)> {
    let lang = Lang::from_name(lang_name).unwrap_or_else(|| panic!("unknown lang {lang_name}"));
    let mut runs = Vec::new();
    let records = wasm.highlight_records(lang, src);
    push_runs_bytes(&mut runs, src, records);
    runs.into_iter()
        .map(|(range, token)| (src[range].to_owned(), token.name()))
        .collect()
}

#[test]
fn wasmi_highlights_rust_js_and_python_samples() {
    let mut wasm = wasmi_host::Wasm::new_patched();
    assert_eq!(wasm.input_ptr(), INPUT);
    assert_eq!(wasm.memory_bytes(), 2 * rt::PAGE);
    assert_eq!(wasm.rust_heap_bytes(), wasm.memory_bytes());
    assert!(!wasm.out_of_fuel());

    for addr in [7304, 7755, 7890, 8140, 8788, 9620] {
        assert_eq!(
            wasm.read_guest_fixed::<1>(addr),
            Some([0]),
            "disabled embedded alias slot {addr} must be zeroed"
        );
    }

    let rust = run_wasmi_tokens(&mut wasm, "rust", "fn main() { let x = 42; }");
    assert_eq!(
        rust,
        vec![
            ("fn ".into(), "keyword.declaration"),
            ("main".into(), "function.definition"),
            ("() { ".into(), "punctuation.bracket"),
            ("let ".into(), "keyword.declaration"),
            ("x ".into(), "variable"),
            ("= ".into(), "operator"),
            ("42".into(), "number"),
            ("; ".into(), "punctuation.delimiter"),
            ("}".into(), "punctuation.bracket"),
        ]
    );

    let js = run_wasmi_tokens(
        &mut wasm,
        "javascript",
        "const msg = \"hi\"; export default msg;",
    );
    assert_eq!(
        js,
        vec![
            ("const ".into(), "keyword.declaration"),
            ("msg ".into(), "variable"),
            ("= ".into(), "operator"),
            ("\"hi\"".into(), "string"),
            ("; ".into(), "punctuation.delimiter"),
            ("export ".into(), "keyword.import"),
            ("default ".into(), "keyword.control"),
            ("msg".into(), "variable"),
            (";".into(), "punctuation.delimiter"),
        ]
    );

    let py = run_wasmi_tokens(&mut wasm, "python", "def add(a, b): return a + b");
    assert_eq!(
        py,
        vec![
            ("def ".into(), "keyword.declaration"),
            ("add".into(), "function.definition"),
            ("(".into(), "punctuation.bracket"),
            ("a".into(), "variable.parameter"),
            (", ".into(), "punctuation.delimiter"),
            ("b".into(), "variable.parameter"),
            (")".into(), "punctuation.bracket"),
            (": ".into(), "punctuation.delimiter"),
            ("return ".into(), "keyword.control"),
            ("a ".into(), "variable"),
            ("+ ".into(), "operator"),
            ("b".into(), "variable"),
        ]
    );

    for invalid in [Lang::PLAIN, Lang::BLOOD, Lang::AUTO] {
        let err = catch_unwind(AssertUnwindSafe(|| {
            let _ = wasm.highlight_records(invalid, "let x = 1;");
        }));
        assert!(err.is_err(), "expected trap for {invalid:?}");
    }
}

#[test]
fn wasmi_rejects_disabled_and_oob_lang_ids() {
    let mut wasm = wasmi_host::Wasm::new_patched();
    for id in DISABLED_LANG_IDS {
        let err = catch_unwind(AssertUnwindSafe(|| {
            let _ = wasm.highlight_records(crate::Lang(id), "<[----");
        }));
        assert!(err.is_err(), "expected trap for disabled lang {id}");
    }
    let err = catch_unwind(AssertUnwindSafe(|| {
        let _ = wasm.highlight_records(crate::Lang(langs::NAME_COUNT as u8), "let x = 1;");
    }));
    assert!(err.is_err(), "expected trap for out-of-range lang id");
    // Instance remains usable after pre-call validation traps.
    let rust = Lang::from_name("rust").unwrap();
    assert!(!wasm.highlight_records(rust, "fn ok() {}").is_empty());
}

#[test]
fn wasmi_respects_fuel_override_and_recovers() {
    let rust = Lang::from_name("rust").unwrap();
    let src = "fn main() { let x = 1; }\n".repeat(64);
    let mut wasm = wasmi_host::Wasm::new_patched();

    rt::FUEL_OVERRIDE_FOR_TEST.set(Some(200));
    let res = catch_unwind(AssertUnwindSafe(|| {
        let _ = wasm.highlight_records(rust, &src);
    }));
    rt::FUEL_OVERRIDE_FOR_TEST.set(None);

    assert!(res.is_err(), "expected wasmi call to trap when out of fuel");
    assert!(
        wasm.out_of_fuel(),
        "expected out_of_fuel() after fuel exhaustion"
    );

    let mut fresh = wasmi_host::Wasm::new_patched();
    assert!(!fresh.highlight_records(rust, &src).is_empty());
    assert!(!fresh.out_of_fuel());
}

#[cfg(feature = "generated")]
#[test]
fn wasmi_matches_generated_backend_for_samples() {
    let samples = [
        ("rust", "fn main() { let x = 42; }\n"),
        ("javascript", "const msg = \"hi\"; export default msg;\n"),
        ("python", "def add(a, b): return a + b\n"),
        (
            "javascript",
            "const caf\u{00e9} = 1; const _\u{03bb}2 = caf\u{00e9} + 2;\n",
        ),
        ("markdown", "```rust\nfn x() {}\n```\n```rst\n\x0c\n```\n"),
    ];
    let mut aot = crate::Wasm::new_patched();
    let mut interp = wasmi_host::Wasm::new_patched();

    for (name, src) in samples {
        let lang = Lang::from_name(name).unwrap_or_else(|| panic!("unknown lang {name}"));
        let gen_rec = aot.highlight_records(lang, src).to_vec();
        let wasmi_rec = interp.highlight_records(lang, src).to_vec();
        assert_eq!(
            wasmi_rec, gen_rec,
            "raw records mismatch for {name}: {src:?}"
        );
    }

    let doc = "pub fn greet(name: &str) {\n    println!(\"hi {name}\");\n}\n";
    let rust = Lang::from_name("rust").unwrap();
    macro_rules! live_snapshot {
        ($w:expr) => {{
            let mut w = $w;
            let len = doc.len() as i32;
            let ptr = w.live_stage(len) as u32 as usize;
            w.write_staged(ptr, doc.as_bytes());
            w.live_init_doc(ptr as i32, len, i32::from(rust.0));
            let _ = w.live_run(i32::MAX, 0, 0);
            let lines = w.live_line_count();
            let mut out = Vec::new();
            for line in 0..lines {
                let blen = w.live_line_byte_len(line) as u32 as usize;
                let ulen = w.live_line_len(line);
                let flags = w.live_line_flags(line);
                let tcnt = w.live_line_tok_count(line);
                let tptr = w.live_line_text_ptr(line) as u32 as usize;
                let text = w.read_line_bytes(tptr, blen).expect("line bytes").to_vec();
                out.push((blen, ulen, flags, tcnt, text));
            }
            (lines, out)
        }};
    }
    assert_eq!(
        live_snapshot!(wasmi_host::Wasm::new_patched()),
        live_snapshot!(crate::Wasm::new_patched()),
        "incremental live snapshot mismatch"
    );
}

#[cfg(not(feature = "generated"))]
#[test]
fn wasmi_highlighter_and_session_smoke() {
    use crate::{HighlightSession, Highlighter};

    let rust = Lang::from_name("rust").unwrap();
    let src = "fn main() {\n    let x = 1;\n}\n";
    let mut h = Highlighter::new();
    let (runs, provisional) = h.highlight_checked(rust, src);
    assert!(!provisional);
    assert!(
        runs.iter()
            .any(|(r, t)| src[r.clone()].trim() == "fn" && t.name() == "keyword.declaration")
    );
    h.shrink_idle();
    assert_eq!(h.heap_bytes(), 0);

    let mut session = HighlightSession::new(rust, src);
    session.flush();
    let mut line0 = Vec::new();
    let _ = session.line_tokens_into(0, &mut line0);
    assert!(line0.iter().any(|(_, t)| t.name() == "keyword.declaration"));
}
