//! `cargo run -p psychoscript-panel --bin psychoscript-bench --profile perf`: the PsychoScript
//! performance gates, measured headless on the example panel. Prints a table, then the numbers as
//! JSON.

#![forbid(unsafe_code)]

fn main() {
    let report = psychoscript_panel::bench::run(psychoscript_panel::bench::Scale::Native);
    println!("{report}");
    println!("{}", report.json());
}
