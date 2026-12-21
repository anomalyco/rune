//! Project scaffolding for `rune new <path>`.

use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::args::{NewArgs, error_fmt, usage_fmt};
use crate::git_rev;
use crate::{CliError, DEFAULT_REPO_URL, DEFAULT_REV, default_patches};

const LOCAL_MANIFEST_DIR: &str = env!("RUNE_LOCAL_MANIFEST_DIR");

const RUST_KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type",
    "unsafe", "use", "where", "while", "abstract", "become", "box", "do", "final", "macro",
    "override", "priv", "try", "typeof", "unsized", "virtual", "yield", "gen",
];

const JAVA_KEYWORDS: &[&str] = &[
    "abstract",
    "assert",
    "boolean",
    "break",
    "byte",
    "case",
    "catch",
    "char",
    "class",
    "const",
    "continue",
    "default",
    "do",
    "double",
    "else",
    "enum",
    "extends",
    "false",
    "final",
    "finally",
    "float",
    "for",
    "goto",
    "if",
    "implements",
    "import",
    "instanceof",
    "int",
    "interface",
    "long",
    "native",
    "new",
    "null",
    "package",
    "private",
    "protected",
    "public",
    "return",
    "short",
    "static",
    "strictfp",
    "super",
    "switch",
    "synchronized",
    "this",
    "throw",
    "throws",
    "transient",
    "true",
    "try",
    "void",
    "volatile",
    "while",
    "_",
];

/// Derives a valid Android package identifier (`dev.rune.<seg>`) from a Cargo package name.
pub fn android_package_id(pkg_name: &str) -> Result<String, CliError> {
    let mut seg = pkg_name.replace('-', "_").to_ascii_lowercase();
    if seg.starts_with('_') {
        seg = format!("app{seg}");
    }
    if JAVA_KEYWORDS.contains(&seg.as_str()) {
        seg.push_str("_app");
    }
    let android_pkg = format!("dev.rune.{seg}");
    crate::android::manifest::validate_android_package_id(&android_pkg)?;
    Ok(android_pkg)
}

/// Renders `AndroidManifest.xml` for a scaffolded `--android` project.
pub fn render_android_manifest(pkg_name: &str) -> Result<String, CliError> {
    let android_pkg = android_package_id(pkg_name)?;
    let lib_stem = pkg_name.replace('-', "_");
    let title = display_title(pkg_name);
    let label = if title.is_empty() { pkg_name } else { &title };
    Ok(format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="{android_pkg}"
    android:versionCode="1"
    android:versionName="0.1.0">

    <uses-sdk
        android:minSdkVersion="26"
        android:targetSdkVersion="35" />

    <uses-permission android:name="android.permission.ACCESS_NETWORK_STATE" />

    <application
        android:label="{label}"
        android:theme="@android:style/Theme.DeviceDefault.NoActionBar"
        android:hasCode="true">
        <uses-library
            android:name="androidx.window.extensions"
            android:required="false" />
        <activity
            android:name="dev.rune.RuneActivity"
            android:exported="true"
            android:hardwareAccelerated="false"
            android:windowSoftInputMode="adjustNothing"
            android:configChanges="orientation|screenSize|screenLayout|smallestScreenSize|uiMode|keyboard|keyboardHidden|navigation|density|fontScale|locale|layoutDirection">
            <meta-data
                android:name="dev.rune.lib_name"
                android:value="{lib_stem}" />
            <intent-filter>
                <action android:name="android.intent.action.MAIN" />
                <category android:name="android.intent.category.LAUNCHER" />
            </intent-filter>
        </activity>
        <provider
            android:name="dev.rune.RuneClipboardProvider"
            android:authorities="{android_pkg}.rune.clipboard"
            android:exported="false"
            android:grantUriPermissions="true" />
        <provider
            android:name="dev.rune.RuneShareProvider"
            android:authorities="{android_pkg}.rune.share"
            android:exported="false"
            android:grantUriPermissions="true" />
    </application>
</manifest>
"#
    ))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuneSource {
    Git { url: String, rev: Option<String> },
    LocalPath(PathBuf),
}

/// Validates a Cargo package name.
pub fn validate_package_name(name: &str) -> Result<(), CliError> {
    let mut chars = name.chars();
    let reason = match chars.next() {
        None => return Err(CliError::usage("package name cannot be empty")),
        Some(first) if !(first.is_ascii_alphabetic() || first == '_') => {
            "must start with an ASCII letter or '_'"
        }
        _ if !chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') => {
            "only ASCII letters, digits, '-' and '_' are allowed"
        }
        _ if RUST_KEYWORDS.contains(&name) => "Rust keyword cannot be used as a package name",
        _ => return Ok(()),
    };
    Err(usage_fmt(format_args!("invalid package name '{name}': {reason}")))
}

/// Executes `rune new`, writing a ready-to-run Rune app to `opts.target`.
pub fn run(opts: &NewArgs) -> Result<(), CliError> {
    let cwd = std::env::current_dir()
        .map_err(|err| error_fmt(format_args!("cannot read current directory: {err}")))?;
    // `join` keeps an absolute path as is.
    let target_dir = cwd.join(&opts.target);

    let inferred = || Some(target_dir.file_name()?.to_str()?.to_owned());
    let pkg_name = opts.name.clone().or_else(inferred).ok_or_else(|| {
        CliError::usage("could not infer package name from path; pass --name <package>")
    })?;
    validate_package_name(&pkg_name)?;

    if !opts.force {
        match fs::read_dir(&target_dir).map(|mut e| e.next().is_some()) {
            Ok(true) => {
                return Err(error_fmt(format_args!(
                    "destination {} already exists and is not empty (pass --force to overwrite)",
                    target_dir.display()
                )));
            }
            Ok(false) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => {
                let shown = target_dir.display();
                return Err(error_fmt(format_args!("failed to inspect {shown}: {err}")));
            }
        }
    }

    let source = if let Some(rune_path) = &opts.rune_path {
        let resolved = crate::config::canonical_or_self(&cwd.join(rune_path))?;
        if !resolved.join("crates/rune/Cargo.toml").is_file() {
            return Err(error_fmt(format_args!(
                "--path {} does not look like a Rune repository (missing crates/rune/Cargo.toml)",
                resolved.display()
            )));
        }
        RuneSource::LocalPath(resolved)
    } else {
        let url = opts.git.as_deref().unwrap_or(DEFAULT_REPO_URL).to_owned();
        let rev = git_rev::resolve_git_rev_with_local(
            opts.rev.as_deref(),
            &url,
            DEFAULT_REPO_URL,
            DEFAULT_REV,
            || resolve_local_checkout_rev(&cwd),
            git_rev::resolve_remote_dev_rev,
        );
        RuneSource::Git { url, rev }
    };

    let patches = match &source {
        RuneSource::LocalPath(root) => fs::read_to_string(root.join("Cargo.toml"))
            .ok()
            .and_then(|t| crate::pins::required_patches_from_manifest(&t).ok())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(default_patches),
        RuneSource::Git { .. } => default_patches(),
    };

    let manifest = render_cargo_toml_with_options(&pkg_name, &source, &patches, opts.android);
    let android_manifest = if opts.android {
        Some(render_android_manifest(&pkg_name)?)
    } else {
        None
    };

    let src_dir = target_dir.join("src");
    fs::create_dir_all(&src_dir)
        .map_err(|err| error_fmt(format_args!("failed to create {}: {err}", src_dir.display())))?;

    write_file(&target_dir.join("Cargo.toml"), &manifest)?;
    write_file(&target_dir.join("rune.toml"), &render_rune_toml(&pkg_name))?;
    if let Some(android_manifest) = android_manifest {
        let raw_title = display_title(&pkg_name);
        let title = if raw_title.is_empty() {
            pkg_name.as_str()
        } else {
            raw_title.as_str()
        };
        write_file(&src_dir.join("app.rs"), &render_shared_app_rs(title))?;
        write_file(&src_dir.join("view.rs"), RENDER_ANDROID_VIEW_RS)?;
        write_file(&src_dir.join("main.rs"), RENDER_ANDROID_MAIN_RS)?;
        write_file(&src_dir.join("lib.rs"), RENDER_ANDROID_LIB_RS)?;
        write_file(&target_dir.join("AndroidManifest.xml"), &android_manifest)?;
    } else {
        let main_rs = render_main_rs(&display_title(&pkg_name));
        write_file(&src_dir.join("main.rs"), &main_rs)?;
        write_file(&src_dir.join("view.rs"), RENDER_VIEW_RS)?;
    }
    write_file(&target_dir.join(".gitignore"), "/target\n")?;
    let readme = render_readme(&pkg_name, &source, opts.android);
    write_file(&target_dir.join("README.md"), &readme)?;

    if !opts.no_git && !target_dir.ancestors().any(|d| d.join(".git").exists()) {
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&target_dir)
            .status()
            .ok();
    }

    if !opts.no_lockfile {
        println!("Generating Cargo.lock...");
        if let Err(err) = generate_lockfile(&target_dir.join("Cargo.toml")) {
            eprintln!(
                "rune new: note: could not generate Cargo.lock ({err}); the project was created and the first build will resolve dependencies instead"
            );
        }
    }

    let target = opts.target.display();
    if opts.android {
        println!(
            "Created Rune app `{pkg_name}` in {target}\n\nNext steps:\n  cd {target}\n  rune dev\n  rune android build --abi x86_64\n  rune android run"
        );
    } else {
        println!(
            "Created Rune app `{pkg_name}` in {target}\n\nNext steps:\n  cd {target}\n  rune dev"
        );
    }
    Ok(())
}

/// Renders the generated project's `Cargo.toml`.
pub fn render_cargo_toml(pkg_name: &str, source: &RuneSource, patches: &[String]) -> String {
    render_cargo_toml_with_options(pkg_name, source, patches, false)
}

/// Renders the generated project's `Cargo.toml`, optionally including `[lib]` for Android (`cdylib` + `rlib`).
pub fn render_cargo_toml_with_options(
    pkg_name: &str,
    source: &RuneSource,
    patches: &[String],
    android: bool,
) -> String {
    let mut out = String::with_capacity(512 + pkg_name.len() + patches.len() * 96);
    write!(
        out,
        "[package]\nname = \"{pkg_name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n"
    )
    .ok();
    if android {
        out.push_str("[lib]\ncrate-type = [\"cdylib\", \"rlib\"]\n\n");
    }
    out.push_str("[features]\nhot = [\"rune/hot\"]\n\n[dependencies]\n");

    match source {
        RuneSource::Git { url, rev } => {
            let spec = GitSpec(url, rev.as_deref());
            writeln!(out, "rune = {spec}\n").ok();
            if rev.is_none() {
                out.push_str(
                    "# Tip: pin a specific `dev` commit with `rev = \"<sha>\"` so builds stay reproducible.\n",
                );
            }
            if !patches.is_empty() {
                out.push_str(
                    "# Cargo does not inherit [patch.crates-io] from dependencies; keep these on the same URL and rev as `rune`.\n[patch.crates-io]\n",
                );
                for patch in patches {
                    writeln!(out, "{patch} = {spec}").ok();
                }
            }
        }
        RuneSource::LocalPath(root) => {
            let rune_crate = root.join("crates/rune");
            writeln!(out, "rune = {{ path = \"{}\" }}\n", TomlPath(&rune_crate)).ok();
            if !patches.is_empty() {
                out.push_str(
                    "# Cargo does not inherit [patch.crates-io] from dependencies; match Rune's root Cargo.toml.\n[patch.crates-io]\n",
                );
                for patch in patches {
                    let vendor = root.join("vendor").join(patch);
                    writeln!(out, "{patch} = {{ path = \"{}\" }}", TomlPath(&vendor)).ok();
                }
            }
        }
    }

    out.push_str(
        "\n[profile.rune-hot]\ninherits = \"dev\"\ndebug = 0\nincremental = true\n\n[profile.rune-hot.package.png]\nopt-level = 3\n\n[profile.rune-hot.package.fdeflate]\nopt-level = 3\n",
    );
    out
}

pub fn render_rune_toml(pkg_name: &str) -> String {
    format!(
        "[dev]\npatch = [\"src/view.rs\", \"src/ui/**/*.rs\"]\nfeatures = []\nbin = \"{pkg_name}\"\n"
    )
}

fn render_main_rs(title: &str) -> String {
    format!(
        r#"#![forbid(unsafe_code)]

mod view;

use rune::AppSpec;

#[derive(Default)]
pub struct State {{
    pub on: bool,
}}

fn main() {{
    rune::run(AppSpec::<State> {{
        scenes: &[("on", |s| s.on = true)],
        ..AppSpec::new("{title}", (360.0, 220.0), State::default, view::view)
    }});
}}

#[cfg(test)]
mod tests {{
    use super::*;
    use rune::{{Env, Runtime}};

    #[test]
    fn tapping_the_switch_springs_the_knob_across() {{
        let env = Env {{
            system_dark: true,
            scale: 2.0,
        }};
        let mut rt = Runtime::new(State::default(), view::view, (360.0, 220.0), env);
        rt.frame(0.0);
        let knob_x = |rt: &Runtime<State>| rt.presented("knob").unwrap().0[0];
        let off = knob_x(&rt);

        let (x, y) = rt.find("switch").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        for _ in 0..6 {{
            rt.frame(1.0 / 60.0);
        }}
        assert!(rt.state.on);
        let mid = knob_x(&rt);
        for _ in 0..60 {{
            rt.frame(1.0 / 60.0);
        }}
        let on = knob_x(&rt);
        assert!(off < mid && mid < on, "knob travels: {{off}} -> {{mid}} -> {{on}}");
        assert!((on - off - 16.0).abs() < 0.01);
    }}
}}
"#
    )
}

const RENDER_VIEW_RS: &str = r#"//! View function for the app.
//! Under `rune dev`, edits to function bodies in this file patch live without restarting.

use rune::tok::{self, motion, type_};
use rune::{Cx, El, col, el, text};

use crate::State;

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let dark = cx.system_dark();
    let t = tok::theme(dark);

    let title = text(if s.on { "Lights on" } else { "Lights off" })
        .font(type_::TITLE)
        .color(t.text);

    let knob = el()
        .key("knob")
        .size(18.0, 18.0)
        .radius(9.0)
        .fill(t.knob)
        .absolute(if s.on { 18.0 } else { 2.0 }, 2.0);

    let switch = el()
        .key("switch")
        .role("switch")
        .label("Lights")
        .checked(s.on)
        .focusable(true)
        .size(38.0, 22.0)
        .radius(11.0)
        .fill(if s.on {
            tok::accent(0, dark)
        } else {
            t.control_off
        })
        .motion(motion::SNAPPY)
        .on_press(|s: &mut State| s.on = !s.on)
        .child(knob);

    col()
        .w_full()
        .h_full()
        .center()
        .gap(16.0)
        .fill(t.bg)
        .child(title)
        .child(switch)
}
"#;

fn render_shared_app_rs(title: &str) -> String {
    format!(
        r#"use rune::AppSpec;

use crate::view;

#[derive(Default)]
pub struct State {{
    pub on: bool,
}}

pub fn start() {{
    rune::run(AppSpec::<State> {{
        scenes: &[("on", |s| s.on = true)],
        ..AppSpec::new("{title}", (360.0, 220.0), State::default, view::view)
    }});
}}

#[cfg(test)]
mod tests {{
    use super::*;
    use rune::{{Env, Runtime}};

    #[test]
    fn tapping_the_switch_springs_the_knob_across() {{
        let env = Env {{
            system_dark: true,
            scale: 2.0,
        }};
        let mut rt = Runtime::new(State::default(), view::view, (360.0, 220.0), env);
        rt.frame(0.0);
        let knob_x = |rt: &Runtime<State>| rt.presented("knob").unwrap().0[0];
        let off = knob_x(&rt);

        let (x, y) = rt.find("switch").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        for _ in 0..6 {{
            rt.frame(1.0 / 60.0);
        }}
        assert!(rt.state.on);
        let mid = knob_x(&rt);
        for _ in 0..60 {{
            rt.frame(1.0 / 60.0);
        }}
        let on = knob_x(&rt);
        assert!(off < mid && mid < on, "knob travels: {{off}} -> {{mid}} -> {{on}}");
        assert!((on - off - 16.0).abs() < 0.01);
    }}
}}
"#
    )
}

const RENDER_ANDROID_MAIN_RS: &str = r#"#![forbid(unsafe_code)]

mod app;
mod view;

pub(crate) use app::State;

fn main() {
    app::start();
}
"#;

const RENDER_ANDROID_LIB_RS: &str = r#"#![forbid(unsafe_code)]

mod app;
mod view;

pub use app::{State, start};

rune::android_main!(app::start);
"#;

const RENDER_ANDROID_VIEW_RS: &str = r#"//! Shared view function for desktop and Android.
//! Under `rune dev`, edits to function bodies in this file patch live without restarting.

use rune::tok::{self, motion, type_};
use rune::{Cx, El, col, el, text};

use crate::State;

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let dark = cx.system_dark();
    let t = tok::theme(dark);
    let [top, right, bottom, left] = cx.safe_area();
    let bottom_pad = bottom.max(cx.keyboard_inset());

    let title = text(if s.on { "Lights on" } else { "Lights off" })
        .font(type_::TITLE)
        .color(t.text);

    let knob = el()
        .key("knob")
        .size(18.0, 18.0)
        .radius(9.0)
        .fill(t.knob)
        .absolute(if s.on { 18.0 } else { 2.0 }, 2.0);

    let switch = el()
        .key("switch")
        .role("switch")
        .label("Lights")
        .checked(s.on)
        .focusable(true)
        .size(38.0, 22.0)
        .radius(11.0)
        .fill(if s.on {
            tok::accent(0, dark)
        } else {
            t.control_off
        })
        .motion(motion::SNAPPY)
        .on_press(|s: &mut State| s.on = !s.on)
        .child(knob);

    col()
        .w_full()
        .h_full()
        .pt(16.0 + top)
        .pr(16.0 + right)
        .pb(16.0 + bottom_pad)
        .pl(16.0 + left)
        .center()
        .gap(16.0)
        .fill(t.bg)
        .child(title)
        .child(switch)
}
"#;

fn render_readme(pkg_name: &str, source: &RuneSource, android: bool) -> String {
    let pin_note = match source {
        RuneSource::Git { rev: Some(rev), .. } => {
            let short = &rev[..rev.len().min(12)];
            format!(
                "Pinned to Rune `dev` revision `{short}`. Update `rune` and every `[patch.crates-io]` entry together, then run `rune check --pins-only`.\n"
            )
        }
        RuneSource::Git { rev: None, .. } => {
            "Tracks Rune `dev`. Pin a specific `rev = \"<sha>\"` on `rune` and every `[patch.crates-io]` entry before shipping, then verify with `rune check --pins-only`.\n".to_string()
        }
        RuneSource::LocalPath(_) => {
            "Configured against a local Rune checkout via `path` dependencies.\n".to_string()
        }
    };

    if android {
        format!(
            "# {pkg_name}\n\nA cross-platform Rune application for desktop and Android.\n\n## Develop\n\n```sh\nrune dev\n```\n\nEdit `src/view.rs` to see live updates. Struct/state or signature changes automatically trigger a rebuild and relaunch.\n\n## Android\n\n```sh\nrune android build --abi x86_64\nrune android run\n```\n\n## Verify\n\n```sh\nrune check\ncargo test\ncargo run -- --snap preview.png --scene on\n```\n\n## Rune pin\n\n{pin_note}"
        )
    } else {
        format!(
            "# {pkg_name}\n\nA Rune desktop application.\n\n## Develop\n\n```sh\nrune dev\n```\n\nEdit `src/view.rs` to see live updates. Struct/state or signature changes automatically trigger a rebuild and relaunch.\n\n## Verify\n\n```sh\nrune check\ncargo test\ncargo run -- --snap preview.png --scene on\n```\n\n## Rune pin\n\n{pin_note}"
        )
    }
}

/// A `{ git = .. }` dependency on `url`, pinned to a revision or tracking `dev`.
struct GitSpec<'a>(&'a str, Option<&'a str>);

impl std::fmt::Display for GitSpec<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let url = self.0;
        match self.1 {
            Some(r) => write!(f, "{{ git = \"{url}\", rev = \"{r}\" }}"),
            None => write!(f, "{{ git = \"{url}\", branch = \"dev\" }}"),
        }
    }
}

struct TomlPath<'a>(&'a Path);

impl std::fmt::Display for TomlPath<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.to_string_lossy().replace('\\', "/"))
    }
}

fn display_title(pkg_name: &str) -> String {
    let mut out = String::with_capacity(pkg_name.len());
    for part in pkg_name.split(['-', '_']).filter(|part| !part.is_empty()) {
        if !out.is_empty() {
            out.push(' ');
        }
        let mut chars = part.chars();
        out.extend(chars.next().map(|first| first.to_ascii_uppercase()));
        out.push_str(chars.as_str());
    }
    out
}

/// Runs `cargo generate-lockfile` for `manifest_path`, inheriting stdio so Cargo's own progress
/// and network diagnostics remain visible.
pub fn generate_lockfile(manifest_path: &Path) -> Result<(), String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
    generate_lockfile_with(&cargo, manifest_path)
}

/// Runs `<cargo_bin> generate-lockfile` for `manifest_path`.
pub fn generate_lockfile_with(cargo_bin: &OsStr, manifest_path: &Path) -> Result<(), String> {
    let mut cmd = Command::new(cargo_bin);
    cmd.arg("generate-lockfile")
        .arg("--manifest-path")
        .arg(manifest_path);
    if let Some(dir) = manifest_path.parent() {
        cmd.current_dir(dir);
    }
    let status = cmd.status().map_err(|err| cargo_invoke_err(&err))?;
    if status.success() {
        return Ok(());
    }
    Err(lockfile_status_err(status.code().unwrap_or(1)))
}

#[cold]
#[inline(never)]
fn cargo_invoke_err(err: &std::io::Error) -> String {
    format!("failed to invoke cargo: {err}")
}

#[cold]
#[inline(never)]
fn lockfile_status_err(code: i32) -> String {
    format!("cargo generate-lockfile exited with status {code}")
}

fn resolve_local_checkout_rev(cwd: &Path) -> Option<String> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let mut candidates = Vec::with_capacity(3);
    candidates.push(Path::new(LOCAL_MANIFEST_DIR));
    candidates.push(cwd);
    if let Some(dir) = exe_dir.as_deref() {
        candidates.push(dir);
    }
    git_rev::resolve_local_upstream_dev_rev(&candidates)
}

fn write_file(path: &Path, content: &str) -> Result<(), CliError> {
    fs::write(path, content)
        .map_err(|err| error_fmt(format_args!("failed to write {}: {err}", path.display())))
}
