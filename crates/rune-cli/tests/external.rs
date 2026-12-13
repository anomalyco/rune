use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_cli::pins::{RUNE_PIN_FILE, RunePin};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-cli-ext-e2e-{tag}-{}-{id}",
            std::process::id()
        ));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

fn write_fake_plugin(dir: &Path, name: &str) -> PathBuf {
    #[cfg(windows)]
    {
        let p = dir.join(format!("rune-{name}.cmd"));
        let script = "@echo off\r\n\
            if \"%~1\"==\"--help\" goto do_help\r\n\
            if \"%~1\"==\"--exit-code\" goto do_exit\r\n\
            echo ARGS=%*\r\n\
            echo RUNE_CLI=%RUNE_CLI%\r\n\
            echo RUNE_CLI_VERSION=%RUNE_CLI_VERSION%\r\n\
            echo RUNE_CLI_REV=%RUNE_CLI_REV%\r\n\
            echo RUNE_PINNED_REV=%RUNE_PINNED_REV%\r\n\
            echo RUNE_WORKSPACE_ROOT=%RUNE_WORKSPACE_ROOT%\r\n\
            echo RUNE_EXTERNAL_DEPTH=%RUNE_EXTERNAL_DEPTH%\r\n\
            exit /b 0\r\n\
            :do_help\r\n\
            echo rune-ui custom help\r\n\
            exit /b 0\r\n\
            :do_exit\r\n\
            exit /b %~2\r\n";
        fs::write(&p, script).expect("write fake cmd");
        p
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join(format!("rune-{name}"));
        let script = "#!/bin/sh\n\
            if [ \"$1\" = \"--help\" ]; then\n\
              echo \"rune-ui custom help\"\n\
              exit 0\n\
            fi\n\
            if [ \"$1\" = \"--exit-code\" ]; then\n\
              exit \"$2\"\n\
            fi\n\
            echo \"ARGS=$*\"\n\
            echo \"RUNE_CLI=$RUNE_CLI\"\n\
            echo \"RUNE_CLI_VERSION=$RUNE_CLI_VERSION\"\n\
            echo \"RUNE_CLI_REV=$RUNE_CLI_REV\"\n\
            echo \"RUNE_PINNED_REV=$RUNE_PINNED_REV\"\n\
            echo \"RUNE_WORKSPACE_ROOT=$RUNE_WORKSPACE_ROOT\"\n\
            echo \"RUNE_EXTERNAL_DEPTH=$RUNE_EXTERNAL_DEPTH\"\n";
        fs::write(&p, script).expect("write fake sh");
        let mut perms = fs::metadata(&p).expect("meta").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&p, perms).expect("chmod");
        p
    }
}

fn write_shadow_probe(dir: &Path, name: &str) {
    #[cfg(windows)]
    {
        let p = dir.join(format!("rune-{name}.cmd"));
        fs::write(&p, "@echo off\r\necho SHADOWED\r\nexit /b 99\r\n").expect("write shadow");
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join(format!("rune-{name}"));
        fs::write(&p, "#!/bin/sh\necho SHADOWED\nexit 99\n").expect("write shadow");
        let mut perms = fs::metadata(&p).expect("meta").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&p, perms).expect("chmod");
    }
}

fn rune_cmd(temp_bin: &Path, empty_home: &Path, cwd: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rune"));
    cmd.current_dir(cwd)
        .env("PATH", temp_bin)
        .env("CARGO_HOME", empty_home)
        .env("HOME", empty_home)
        .env("USERPROFILE", empty_home)
        .env_remove("RUNE_PINNED_REV")
        .env_remove("RUNE_WORKSPACE_ROOT")
        .env_remove("RUNE_EXTERNAL_DEPTH");
    cmd
}

#[test]
fn external_subcommand_executes_forwards_args_env_exit_code_and_help() {
    let temp_bin = TempDir::new("bin");
    let empty_home = TempDir::new("home");
    let workspace = TempDir::new("ws");
    let outside = TempDir::new("outside");

    let plugin_path = write_fake_plugin(temp_bin.path(), "ui");
    write_shadow_probe(temp_bin.path(), "version");
    write_shadow_probe(temp_bin.path(), "dev");

    let rev = "0123456789abcdef0123456789abcdef01234567";
    fs::write(
        workspace.path().join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .expect("write Cargo.toml");
    fs::write(
        workspace.path().join(RUNE_PIN_FILE),
        RunePin::new(rev, &["wgpu-hal".to_string()]).render(),
    )
    .expect("write .rune-pin.json");

    // 1. `rune ui add dialog --dry-run` inside a pinned Rune workspace.
    let out = rune_cmd(temp_bin.path(), empty_home.path(), workspace.path())
        .args(["ui", "add", "dialog", "--dry-run"])
        .output()
        .expect("run rune ui");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.lines().any(|l| l.trim() == "ARGS=add dialog --dry-run"),
        "unexpected stdout:\n{stdout}"
    );
    assert!(
        stdout
            .lines()
            .any(|l| l.trim() == format!("RUNE_CLI_VERSION={}", env!("CARGO_PKG_VERSION"))),
        "missing RUNE_CLI_VERSION:\n{stdout}"
    );
    assert!(
        stdout
            .lines()
            .any(|l| l.trim().starts_with("RUNE_CLI=") && l.trim().len() > "RUNE_CLI=".len()),
        "missing RUNE_CLI:\n{stdout}"
    );
    assert!(
        stdout.lines().any(|l| l.trim() == format!("RUNE_PINNED_REV={rev}")),
        "missing RUNE_PINNED_REV:\n{stdout}"
    );
    assert!(
        stdout
            .lines()
            .any(|l| l.trim().starts_with("RUNE_WORKSPACE_ROOT=")
                && l.trim().ends_with(workspace.path().file_name().unwrap().to_str().unwrap())),
        "missing RUNE_WORKSPACE_ROOT:\n{stdout}"
    );
    assert!(
        stdout.lines().any(|l| l.trim() == "RUNE_EXTERNAL_DEPTH=1"),
        "missing RUNE_EXTERNAL_DEPTH:\n{stdout}"
    );

    // 2. Outside a Rune workspace, stale inherited RUNE_PINNED_REV and RUNE_WORKSPACE_ROOT are cleared.
    let out_outside = rune_cmd(temp_bin.path(), empty_home.path(), outside.path())
        .env("RUNE_WORKSPACE_ROOT", "/stale/parent/workspace")
        .env("RUNE_PINNED_REV", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        .args(["ui", "status"])
        .output()
        .expect("run rune ui outside");
    assert!(out_outside.status.success());
    let stdout_outside = String::from_utf8_lossy(&out_outside.stdout);
    assert!(stdout_outside.lines().any(|l| l.trim() == "RUNE_PINNED_REV="));
    assert!(stdout_outside.lines().any(|l| l.trim() == "RUNE_WORKSPACE_ROOT="));

    // 3. Non-zero exit code is propagated verbatim without extra `rune:` stderr wrapper.
    let out_code = rune_cmd(temp_bin.path(), empty_home.path(), outside.path())
        .args(["ui", "--exit-code", "42"])
        .output()
        .expect("run rune ui --exit-code");
    assert_eq!(out_code.status.code(), Some(42));
    assert!(
        out_code.stderr.is_empty(),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&out_code.stderr)
    );

    #[cfg(windows)]
    {
        let out_win_code = rune_cmd(temp_bin.path(), empty_home.path(), outside.path())
            .args(["ui", "--exit-code", "3010"])
            .output()
            .expect("run rune ui --exit-code 3010");
        assert_eq!(out_win_code.status.code(), Some(3010));
        assert!(out_win_code.stderr.is_empty());
    }

    // 4. `rune help ui` delegates to `rune-ui --help`.
    let out_help_ui = rune_cmd(temp_bin.path(), empty_home.path(), outside.path())
        .args(["help", "ui"])
        .output()
        .expect("run rune help ui");
    assert!(out_help_ui.status.success());
    assert!(String::from_utf8_lossy(&out_help_ui.stdout).contains("rune-ui custom help"));

    // 5. `rune --help` and `rune --list` discover `ui` and never list shadowed built-ins.
    let out_help = rune_cmd(temp_bin.path(), empty_home.path(), outside.path())
        .arg("--help")
        .output()
        .expect("run rune --help");
    assert!(out_help.status.success());
    let help_stdout = String::from_utf8_lossy(&out_help.stdout);
    assert!(help_stdout.contains("--list"));
    assert!(help_stdout.contains("External commands:"));
    assert!(help_stdout.contains(&plugin_path.display().to_string()));
    let ext_section = help_stdout.split("External commands:").nth(1).unwrap_or("");
    assert!(ext_section.contains("ui"));
    assert!(!ext_section.contains("version"));
    assert!(!ext_section.contains("dev"));

    let out_list = rune_cmd(temp_bin.path(), empty_home.path(), outside.path())
        .arg("--list")
        .output()
        .expect("run rune --list");
    assert!(out_list.status.success());
    let list_stdout = String::from_utf8_lossy(&out_list.stdout);
    assert!(list_stdout.contains("Installed commands:"));
    assert!(list_stdout.contains(&format!("(external: {})", plugin_path.display())));
    assert!(!list_stdout.contains("rune-version"));
    assert!(!list_stdout.contains("rune-dev"));

    // 6. Built-ins always win over matching `rune-<builtin>` on PATH.
    let out_ver = rune_cmd(temp_bin.path(), empty_home.path(), outside.path())
        .arg("version")
        .output()
        .expect("run rune version");
    assert!(out_ver.status.success());
    let ver_stdout = String::from_utf8_lossy(&out_ver.stdout);
    assert!(ver_stdout.starts_with("rune "));
    assert!(!ver_stdout.contains("SHADOWED"));

    // 7. Unknown command with no binary preserves exact error message and exit code 2.
    let out_unknown = rune_cmd(temp_bin.path(), empty_home.path(), outside.path())
        .arg("definitely-missing")
        .output()
        .expect("run rune definitely-missing");
    assert_eq!(out_unknown.status.code(), Some(2));
    let unknown_stderr = String::from_utf8_lossy(&out_unknown.stderr);
    assert!(
        unknown_stderr.contains(
            "unknown command 'definitely-missing'. Run `rune --help` to see available commands."
        ),
        "unexpected stderr: {unknown_stderr}"
    );

    // 8. Recursion guard aborts cleanly at depth >= 16.
    let out_recurse = rune_cmd(temp_bin.path(), empty_home.path(), outside.path())
        .env("RUNE_EXTERNAL_DEPTH", "16")
        .args(["ui", "add"])
        .output()
        .expect("run rune ui recursive");
    assert!(!out_recurse.status.success());
    assert!(
        String::from_utf8_lossy(&out_recurse.stderr).contains("recursion limit"),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&out_recurse.stderr)
    );
}

#[cfg(unix)]
#[test]
fn external_subcommand_forwards_non_utf8_args_verbatim() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::PermissionsExt;

    let temp_bin = TempDir::new("non-utf8-bin");
    let empty_home = TempDir::new("non-utf8-home");
    let work = TempDir::new("non-utf8-work");

    let plugin = temp_bin.path().join("rune-raw");
    fs::write(&plugin, "#!/bin/sh\nprintf '%s' \"$1\" > \"$2\"\n").expect("write rune-raw");
    let mut perms = fs::metadata(&plugin).expect("meta").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&plugin, perms).expect("chmod");

    let raw_bytes = b"pre\xffpost".to_vec();
    let raw_arg = OsString::from_vec(raw_bytes.clone());
    let out_file = work.path().join("captured.bin");

    let out = rune_cmd(temp_bin.path(), empty_home.path(), work.path())
        .arg("raw")
        .arg(&raw_arg)
        .arg(&out_file)
        .output()
        .expect("run rune raw");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(fs::read(&out_file).expect("read captured"), raw_bytes);
}
