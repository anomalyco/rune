use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use super::{CREATE_NO_WINDOW, command};

#[test]
fn create_no_window_matches_win32_constant() {
    assert_eq!(CREATE_NO_WINDOW, 0x0800_0000);
}

#[test]
fn command_accepts_as_ref_os_str_inputs_and_preserves_defaults() {
    let from_str = command("git");
    assert_eq!(from_str.get_program(), OsStr::new("git"));
    assert_eq!(from_str.get_args().count(), 0);
    assert_eq!(from_str.get_envs().count(), 0);
    assert_eq!(from_str.get_current_dir(), None);

    let owned = String::from("rg");
    assert_eq!(command(owned).get_program(), OsStr::new("rg"));

    let path = Path::new("/usr/bin/env");
    assert_eq!(command(path).get_program(), path.as_os_str());

    let path_buf = PathBuf::from("helper-bin");
    assert_eq!(command(&path_buf).get_program(), path_buf.as_os_str());
    assert_eq!(command(path_buf).get_program(), OsStr::new("helper-bin"));

    let os_str = OsStr::new("tool");
    assert_eq!(command(os_str).get_program(), os_str);

    let os_string = OsString::from("tool-owned");
    assert_eq!(command(os_string).get_program(), OsStr::new("tool-owned"));
}

#[test]
fn command_supports_standard_builder_chaining() {
    let mut cmd = command("git");
    cmd.args(["status", "--porcelain"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .current_dir(Path::new("."));

    assert_eq!(cmd.get_program(), OsStr::new("git"));
    let args: Vec<&OsStr> = cmd.get_args().collect();
    assert_eq!(args, [OsStr::new("status"), OsStr::new("--porcelain")]);
    let envs: Vec<(&OsStr, Option<&OsStr>)> = cmd.get_envs().collect();
    assert_eq!(envs, [(OsStr::new("GIT_OPTIONAL_LOCKS"), Some(OsStr::new("0")))]);
    assert_eq!(cmd.get_current_dir(), Some(Path::new(".")));
}
