//! Windows thin-launcher probe binary stub (full companion-DLL linking tests wired in Phase C3).

#![forbid(unsafe_code)]

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--version") {
        println!("rune-thin-probe 0.0.1-thin (dev)");
        return;
    }
    if args.get(1).map(String::as_str) == Some("--apply-update") {
        rune_update::apply::run_if_asked(|| None);
    }
}
