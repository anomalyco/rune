//! Hermetic integration tests verifying that `rune bundle` honors `CARGO_TARGET_DIR`,
//! `CARGO_BUILD_TARGET_DIR`, `.cargo/config.toml` `[build] target-dir`, and
//! `$CARGO_HOME/config.toml` `[build] target-dir` without requiring `--target-dir`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_json::Value;

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-cli-bundle-td-{tag}-{}-{id}",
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

fn host_dir_format() -> &'static str {
    if cfg!(target_os = "macos") {
        "app"
    } else if cfg!(target_os = "windows") {
        "win-dir"
    } else {
        "linux-dir"
    }
}

fn canonical(path: &Path) -> PathBuf {
    let p = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    {
        if let Some(s) = p.to_str()
            && let Some(stripped) = s.strip_prefix(r"\\?\")
        {
            return PathBuf::from(stripped);
        }
    }
    p
}

fn write_minimal_app(dir: &Path, name: &str) {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"
        ),
    )
    .unwrap();
}

fn isolated_rune_cmd(cwd: &Path, cargo_home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rune"));
    cmd.current_dir(cwd)
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET_DIR")
        .env("CARGO_HOME", cargo_home);
    cmd
}

fn run_bundle_json(cmd: &mut Command) -> Value {
    let out = cmd.output().expect("spawn rune bundle");
    assert!(
        out.status.success(),
        "rune bundle failed (status {:?}):\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).expect("utf-8 stdout");
    rune_json::parse_owned(&stdout).expect("parse bundle json")
}

fn first_artifact_path(receipt: &Value) -> PathBuf {
    let path = receipt
        .get("artifacts")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|a| a.get("path"))
        .and_then(Value::as_str)
        .expect("artifact path in receipt");
    PathBuf::from(path)
}

#[test]
fn rune_bundle_respects_project_cargo_config_target_dir_and_defaults() {
    let td = TempDir::new("project-cfg");
    let app = td.path().join("app");
    let cargo_home = td.path().join("cargo-home");
    fs::create_dir_all(&cargo_home).unwrap();
    write_minimal_app(&app, "cfg-app");

    // 1. Default (unconfigured): dry-run plans artifacts under <workspace>/target/bundle.
    let mut default_cmd = isolated_rune_cmd(&app, &cargo_home);
    default_cmd.args([
        "bundle",
        "--debug",
        "--format",
        host_dir_format(),
        "--dry-run",
        "--json",
    ]);
    let default_receipt = run_bundle_json(&mut default_cmd);
    let default_artifact = first_artifact_path(&default_receipt);
    assert_eq!(
        default_artifact.parent().unwrap(),
        canonical(&app).join("target").join("bundle")
    );

    // 2. `.cargo/config.toml` `[build] target-dir` (relative) works end-to-end without `--target-dir`.
    fs::create_dir_all(app.join(".cargo")).unwrap();
    fs::write(
        app.join(".cargo/config.toml"),
        "[build]\ntarget-dir = \"custom-cfg-target\"\n",
    )
    .unwrap();
    let mut cfg_cmd = isolated_rune_cmd(&app, &cargo_home);
    cfg_cmd.args(["bundle", "--debug", "--format", host_dir_format(), "--json"]);
    let cfg_receipt = run_bundle_json(&mut cfg_cmd);
    let cfg_artifact = first_artifact_path(&cfg_receipt);
    assert!(
        cfg_artifact.exists(),
        "expected bundled artifact at {}",
        cfg_artifact.display()
    );
    assert_eq!(
        canonical(cfg_artifact.parent().unwrap()),
        canonical(&app.join("custom-cfg-target/bundle"))
    );
    assert!(
        !app.join("target").exists(),
        "must not fall back to or create <workspace>/target"
    );

    // 3. Explicit `-o/--out-dir` keeps the custom output directory while reading the built binary
    //    from `.cargo/config.toml`'s `[build] target-dir`.
    let explicit_out = td.path().join("explicit-out");
    let mut out_cmd = isolated_rune_cmd(&app, &cargo_home);
    out_cmd.args([
        "bundle",
        "--debug",
        "--format",
        host_dir_format(),
        "--out-dir",
        &explicit_out.to_string_lossy(),
        "--json",
    ]);
    let out_receipt = run_bundle_json(&mut out_cmd);
    let out_artifact = first_artifact_path(&out_receipt);
    assert!(out_artifact.exists());
    assert_eq!(
        canonical(out_artifact.parent().unwrap()),
        canonical(&explicit_out)
    );
}

#[test]
fn rune_bundle_respects_cargo_home_config_and_env_and_cli_precedence() {
    let td = TempDir::new("env-and-home");
    let app = td.path().join("app");
    let cargo_home = td.path().join("cargo-home");
    fs::create_dir_all(&cargo_home).unwrap();
    write_minimal_app(&app, "env-app");

    // 1. `$CARGO_HOME/config.toml` `[build] target-dir` (same mechanism as `~/.cargo/config.toml`).
    let global_target = td.path().join("global-cargo-target");
    let global_toml_path = global_target.to_string_lossy().replace('\\', "/");
    fs::write(
        cargo_home.join("config.toml"),
        format!("[build]\ntarget-dir = \"{global_toml_path}\"\n"),
    )
    .unwrap();
    let mut home_cmd = isolated_rune_cmd(&app, &cargo_home);
    home_cmd.args(["bundle", "--debug", "--format", host_dir_format(), "--json"]);
    let home_receipt = run_bundle_json(&mut home_cmd);
    let home_artifact = first_artifact_path(&home_receipt);
    assert!(home_artifact.exists());
    assert_eq!(
        canonical(home_artifact.parent().unwrap()),
        canonical(&global_target.join("bundle"))
    );
    assert!(!app.join("target").exists());

    // 2. Relative `CARGO_TARGET_DIR` overrides `$CARGO_HOME/config.toml` and resolves against cwd.
    let mut env_cmd = isolated_rune_cmd(&app, &cargo_home);
    env_cmd
        .env("CARGO_TARGET_DIR", "rel-env-target")
        .args(["bundle", "--debug", "--format", host_dir_format(), "--json"]);
    let env_receipt = run_bundle_json(&mut env_cmd);
    let env_artifact = first_artifact_path(&env_receipt);
    assert!(env_artifact.exists());
    assert_eq!(
        canonical(env_artifact.parent().unwrap()),
        canonical(&app.join("rel-env-target/bundle"))
    );

    // 3. Explicit `--target-dir` overrides both `CARGO_TARGET_DIR` and `$CARGO_HOME/config.toml`.
    let cli_target = td.path().join("cli-override-target");
    let mut cli_cmd = isolated_rune_cmd(&app, &cargo_home);
    cli_cmd
        .env("CARGO_TARGET_DIR", "rel-env-target")
        .args([
            "bundle",
            "--debug",
            "--format",
            host_dir_format(),
            "--target-dir",
            &cli_target.to_string_lossy(),
            "--json",
        ]);
    let cli_receipt = run_bundle_json(&mut cli_cmd);
    let cli_artifact = first_artifact_path(&cli_receipt);
    assert!(cli_artifact.exists());
    assert_eq!(
        canonical(cli_artifact.parent().unwrap()),
        canonical(&cli_target.join("bundle"))
    );
}

#[cfg(target_os = "macos")]
#[test]
fn rune_bundle_macos_privileged_updater_helper_builds_into_custom_cargo_target_dir() {
    let td = TempDir::new("priv-helper");
    let app = td.path().join("app");
    let cargo_home = td.path().join("cargo-home");
    fs::create_dir_all(&cargo_home).unwrap();
    fs::create_dir_all(app.join("src/bin")).unwrap();
    fs::write(app.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(app.join("src/bin/app-updater.rs"), "fn main() {}\n").unwrap();
    fs::write(
        app.join("Cargo.toml"),
        concat!(
            "[package]\nname = \"helper-demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            "[[bin]]\nname = \"helper-demo\"\npath = \"src/main.rs\"\n",
            "[[bin]]\nname = \"app-updater\"\npath = \"src/bin/app-updater.rs\"\n",
        ),
    )
    .unwrap();
    fs::write(
        app.join("rune.toml"),
        concat!(
            "[bundle]\n",
            "id = \"com.example.helper-demo\"\n",
            "name = \"HelperDemo\"\n",
            "[bundle.privileged_updater]\n",
            "bin = \"app-updater\"\n",
            "identifier = \"com.example.helper-demo.updater\"\n",
        ),
    )
    .unwrap();

    let shared_target = td.path().join("helper-shared-target");
    let shared_toml = shared_target.to_string_lossy().replace('\\', "/");
    fs::create_dir_all(app.join(".cargo")).unwrap();
    fs::write(
        app.join(".cargo/config.toml"),
        format!("[build]\ntarget-dir = \"{shared_toml}\"\n"),
    )
    .unwrap();

    let mut cmd = isolated_rune_cmd(&app, &cargo_home);
    cmd.args([
        "bundle",
        "--debug",
        "--format",
        "app",
        "--allow-unsigned-privileged-updater",
        "--json",
    ]);
    let receipt = run_bundle_json(&mut cmd);
    let app_bundle = first_artifact_path(&receipt);
    assert!(app_bundle.join("Contents/MacOS/app-updater").is_file());
    assert!(!app.join("target").exists());
}
