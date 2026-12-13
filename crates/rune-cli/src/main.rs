#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::io::Write as _;

fn main() {
    let args: Vec<OsString> = std::env::args_os().collect();
    if let Err(err) = rune_cli::run_os(&args) {
        if !err.message.is_empty() {
            eprintln!("rune: {}", err.message);
        }
        std::io::stdout().flush().ok();
        std::io::stderr().flush().ok();
        std::process::exit(rune_cli::exit_code_for_error(&err));
    }
}
