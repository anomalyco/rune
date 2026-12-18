//! Public-API tests verifying `rune::process::command` and `rune::process::CREATE_NO_WINDOW`.

use std::ffi::OsStr;

#[test]
fn rune_process_command_reexport() {
    assert_eq!(rune::process::CREATE_NO_WINDOW, 0x0800_0000);

    let mut cmd: std::process::Command = rune::process::command("helper");
    assert_eq!(cmd.get_program(), OsStr::new("helper"));
    assert_eq!(cmd.get_args().count(), 0);
    assert_eq!(cmd.get_envs().count(), 0);
    assert_eq!(cmd.get_current_dir(), None);

    cmd.arg("--version");
    let args: Vec<&OsStr> = cmd.get_args().collect();
    assert_eq!(args, [OsStr::new("--version")]);
}
