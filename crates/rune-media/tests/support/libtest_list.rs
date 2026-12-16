//! Minimal libtest `--list` support for `harness = false` test binaries.
//!
//! cargo-nextest discovers tests by running each binary with `--list --format terse` (and again
//! with `--ignored`) and parsing `<name>: test` lines from stdout. A harness-less `main` that
//! ignores its arguments would run the whole suite during discovery and print its own output,
//! which nextest rejects. Call [`answered_list`] first and return when it reports `true`.

/// Answers a libtest `--list` request for a binary holding one test named `name`.
///
/// Returns `true` when the arguments asked for a listing (the caller should exit without running
/// anything), `false` when the binary should run its suite. The single test is not ignored, so an
/// `--ignored` listing is empty.
pub fn answered_list(name: &str) -> bool {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.iter().any(|a| a == "--list") {
        return false;
    }
    if !args.iter().any(|a| a == "--ignored") {
        println!("{name}: test");
    }
    true
}
