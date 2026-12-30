//! In-app secure browser authentication sessions (`Tx::open_auth`, `Tx::open_auth_with`).

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_shell::auth_session::*;

#[cfg(test)]
#[path = "auth_session/tests.rs"]
mod tests;
