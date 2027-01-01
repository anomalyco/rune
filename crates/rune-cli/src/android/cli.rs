//! Argument parser and help text for `rune android build` and `rune android run`.

use std::path::PathBuf;

use crate::CliError;
use crate::android::{AndroidAbi, StripMode};
use crate::args::{Command, split_flag, usage_fmt, value_or_next};

pub(crate) const ANDROID_HELP: &str = "Build, sign, install, and run Android APKs for Rune apps without Gradle, Bash, or Python.

Usage:
  rune android build [options]
  rune android run [options]

Build options (shared by `build` and `run`):
  --manifest-path <Cargo.toml>    Path to the app's Cargo.toml (auto-detected by default)
  -p, --package <name>            Cargo package name
  -F, --features <a,b>            Extra Cargo features (repeatable or comma-separated)
  --no-default-features           Pass --no-default-features to Cargo
  --release                       Build native libraries in release profile
  --strip <none|debuginfo|symbols>
                                  Native .so strip mode for the packaged APK (default: debuginfo;
                                  `symbols` runs llvm-strip --strip-all, `none` keeps symbols)
  --keep-debug-symbols            Shorthand for `--strip none`; keep DWARF debug symbols in the
                                  packaged .so instead of stripping the staged copy
  --compress-native-libs          Deflate lib/<abi>/*.so and classes*.dex (level 9) and set
                                  android:extractNativeLibs=\"true\" if omitted (opt-in)
  --minify                        Shrink/optimize DEX with R8 (falls back to d8 if unavailable)
  --proguard-rules <file>         Extra R8/ProGuard keep rules file (repeatable)
  --compact                       Shorthand enabling --compress-native-libs, --minify, and
                                  defaulting --strip to `symbols` (unless overridden)
  --abi <abi>                     Target ABI: arm64-v8a, armeabi-v7a, x86_64, x86
                                  (repeatable or comma-separated; multiple ABIs pack into
                                  one universal APK by default)
  --split-per-abi                 Emit one APK per requested ABI instead of a universal APK
  --android-manifest <file>       Path to AndroidManifest.xml (default: <crate>/AndroidManifest.xml)
  --res <dir>                     Android resources directory compiled via `aapt2 compile --dir`
  --source <path>                 Extra Kotlin/Java source directory or file (repeatable)
  --library <path>                Android .jar/.aar library file or directory (repeatable)
  --jni-libs <dir>                Extra native .so directory (`<dir>/<abi>/*.so`, repeatable)
  --rune-kotlin-dir <dir>         Override Rune's Kotlin host sources (`dev.rune.*`)
  --min-sdk <api>                 Minimum Android API level (default: manifest minSdkVersion or 26)
  --compile-sdk <api>             Specific SDK platform API under $ANDROID_HOME/platforms
  --sdk <dir>                     Override Android SDK root (else ANDROID_HOME / ANDROID_SDK_ROOT)
  --ndk <dir>                     Override Android NDK root (else ANDROID_NDK_LATEST_HOME / ANDROID_NDK_HOME)
  --target-dir <dir>              Override Cargo target directory
  -o, --out-dir <dir>             Output directory for built APK(s)
  --lib-name <stem>               Override native library stem (without `lib` prefix or `.so`)
  --keystore <file>               Release signing keystore (env: RUNE_ANDROID_KEYSTORE)
  --store-pass <pass>             Keystore password (env: RUNE_ANDROID_STORE_PASS)
  --key-alias <alias>             Signing key alias (env: RUNE_ANDROID_KEY_ALIAS)
  --key-pass <pass>               Signing key password (env: RUNE_ANDROID_KEY_PASS; defaults to store-pass)
  --require-symbol <sym>          Additional required exported symbol for .so check (repeatable)
  --skip-so-check                 Skip native .so symbol and DT_NEEDED verification
  --dry-run                       Resolve toolchain and print the build plan without executing
  -h, --help                      Show this help message

Run-only options (`rune android run`):
  -s, --serial <id>               Target adb device or emulator serial
  --activity <name>               Launch activity name (default: manifest LAUNCHER or dev.rune.RuneActivity)
  --inspect-socket <addr>         Pass `--es dev.rune.INSPECT_SOCKET <addr>` on launch
  --no-launch                     Install the APK with `adb install -r` without launching it

Configuration:
  Defaults can be stored in `Cargo.toml` under `[package.metadata.rune.android]` or in
  `rune.toml` under `[android]` (precedence: defaults < Cargo.toml < rune.toml < env < CLI).
";

/// Options for `rune android build`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AndroidBuildArgs {
    pub manifest_path: Option<PathBuf>,
    pub package: Option<String>,
    pub features: Vec<String>,
    pub no_default_features: bool,
    pub release: bool,
    pub strip: Option<StripMode>,
    pub keep_debug_symbols: bool,
    pub compress_native_libs: bool,
    pub minify: bool,
    pub compact: bool,
    pub proguard_rules: Vec<PathBuf>,
    pub abis: Vec<AndroidAbi>,
    pub split_per_abi: bool,
    pub android_manifest: Option<PathBuf>,
    pub res_dir: Option<PathBuf>,
    pub sources: Vec<PathBuf>,
    pub libraries: Vec<PathBuf>,
    pub jni_libs: Vec<PathBuf>,
    pub rune_kotlin_dir: Option<PathBuf>,
    pub min_sdk: Option<u32>,
    pub compile_sdk: Option<u32>,
    pub sdk_dir: Option<PathBuf>,
    pub ndk_dir: Option<PathBuf>,
    pub target_dir: Option<PathBuf>,
    pub out_dir: Option<PathBuf>,
    pub lib_name: Option<String>,
    pub keystore: Option<PathBuf>,
    pub store_pass: Option<String>,
    pub key_alias: Option<String>,
    pub key_pass: Option<String>,
    pub skip_so_check: bool,
    pub require_symbols: Vec<String>,
    pub dry_run: bool,
}

/// Options for `rune android run`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AndroidRunArgs {
    pub build: AndroidBuildArgs,
    pub serial: Option<String>,
    pub activity: Option<String>,
    pub inspect_socket: Option<String>,
    pub no_launch: bool,
}

/// Parsed `rune android` subcommand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AndroidCommand {
    Build(AndroidBuildArgs),
    Run(AndroidRunArgs),
}

pub(crate) fn parse_android(args: &[String]) -> Result<Command, CliError> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Ok(Command::Help(Some("android".to_string())));
    };
    match sub {
        "-h" | "--help" => Ok(Command::Help(Some("android".to_string()))),
        "build" => parse_build_or_run(&args[1..], false),
        "run" => parse_build_or_run(&args[1..], true),
        other => Err(usage_fmt(format_args!(
            "unknown `rune android` subcommand '{other}'; expected `build` or `run`"
        ))),
    }
}

fn parse_build_or_run(args: &[String], is_run: bool) -> Result<Command, CliError> {
    let sub_name = if is_run { "rune android run" } else { "rune android build" };
    let mut build = AndroidBuildArgs::default();
    let mut serial = None;
    let mut activity = None;
    let mut inspect_socket = None;
    let mut no_launch = false;

    let mut i = 0;
    while i < args.len() {
        let raw = args[i].as_str();
        let (flag, inline) = split_flag(raw);
        match flag {
            "-h" | "--help" => return Ok(Command::Help(Some("android".to_string()))),
            "--manifest-path" => {
                let v = value_or_next(args, &mut i, "--manifest-path", inline)?;
                build.manifest_path = Some(PathBuf::from(v));
            }
            "-p" | "--package" => {
                let v = value_or_next(args, &mut i, "--package", inline)?;
                build.package = Some(v.to_string());
            }
            "-F" | "--features" => {
                let v = value_or_next(args, &mut i, "--features", inline)?;
                for feat in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    build.features.push(feat.to_string());
                }
            }
            "--no-default-features" => {
                reject_inline(flag, inline)?;
                build.no_default_features = true;
            }
            "--release" => {
                reject_inline(flag, inline)?;
                build.release = true;
            }
            "--strip" => {
                let v = value_or_next(args, &mut i, "--strip", inline)?;
                build.strip = Some(StripMode::parse(v)?);
            }
            "--keep-debug-symbols" => {
                reject_inline(flag, inline)?;
                build.keep_debug_symbols = true;
            }
            "--compress-native-libs" => {
                reject_inline(flag, inline)?;
                build.compress_native_libs = true;
            }
            "--minify" => {
                reject_inline(flag, inline)?;
                build.minify = true;
            }
            "--compact" => {
                reject_inline(flag, inline)?;
                build.compact = true;
            }
            "--proguard-rules" => {
                let v = value_or_next(args, &mut i, "--proguard-rules", inline)?;
                build.proguard_rules.push(PathBuf::from(v));
            }
            "--abi" => {
                let v = value_or_next(args, &mut i, "--abi", inline)?;
                let mut added = 0usize;
                for item in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    let abi = AndroidAbi::parse(item)?;
                    if !build.abis.contains(&abi) {
                        build.abis.push(abi);
                    }
                    added += 1;
                }
                if added == 0 {
                    return Err(CliError::usage("--abi requires at least one ABI value"));
                }
            }
            "--split-per-abi" => {
                reject_inline(flag, inline)?;
                build.split_per_abi = true;
            }
            "--android-manifest" => {
                let v = value_or_next(args, &mut i, "--android-manifest", inline)?;
                build.android_manifest = Some(PathBuf::from(v));
            }
            "--res" => {
                let v = value_or_next(args, &mut i, "--res", inline)?;
                build.res_dir = Some(PathBuf::from(v));
            }
            "--source" => {
                let v = value_or_next(args, &mut i, "--source", inline)?;
                build.sources.push(PathBuf::from(v));
            }
            "--library" => {
                let v = value_or_next(args, &mut i, "--library", inline)?;
                if v.trim().is_empty() {
                    return Err(CliError::usage(
                        "--library requires a `.jar`, `.aar`, or directory path",
                    ));
                }
                build.libraries.push(PathBuf::from(v));
            }
            "--jni-libs" => {
                let v = value_or_next(args, &mut i, "--jni-libs", inline)?;
                if v.trim().is_empty() {
                    return Err(CliError::usage("--jni-libs requires a directory path"));
                }
                build.jni_libs.push(PathBuf::from(v));
            }
            "--rune-kotlin-dir" => {
                let v = value_or_next(args, &mut i, "--rune-kotlin-dir", inline)?;
                build.rune_kotlin_dir = Some(PathBuf::from(v));
            }
            "--min-sdk" => {
                let v = value_or_next(args, &mut i, "--min-sdk", inline)?;
                build.min_sdk = Some(parse_positive_u32("--min-sdk", v)?);
            }
            "--compile-sdk" => {
                let v = value_or_next(args, &mut i, "--compile-sdk", inline)?;
                build.compile_sdk = Some(parse_positive_u32("--compile-sdk", v)?);
            }
            "--sdk" => {
                let v = value_or_next(args, &mut i, "--sdk", inline)?;
                build.sdk_dir = Some(PathBuf::from(v));
            }
            "--ndk" => {
                let v = value_or_next(args, &mut i, "--ndk", inline)?;
                build.ndk_dir = Some(PathBuf::from(v));
            }
            "--target-dir" => {
                let v = value_or_next(args, &mut i, "--target-dir", inline)?;
                build.target_dir = Some(PathBuf::from(v));
            }
            "-o" | "--out-dir" => {
                let v = value_or_next(args, &mut i, "--out-dir", inline)?;
                build.out_dir = Some(PathBuf::from(v));
            }
            "--lib-name" => {
                let v = value_or_next(args, &mut i, "--lib-name", inline)?;
                build.lib_name = Some(v.to_string());
            }
            "--keystore" => {
                let v = value_or_next(args, &mut i, "--keystore", inline)?;
                build.keystore = Some(PathBuf::from(v));
            }
            "--store-pass" | "--keystore-pass" => {
                let v = value_or_next(args, &mut i, flag, inline)?;
                build.store_pass = Some(v.to_string());
            }
            "--key-alias" => {
                let v = value_or_next(args, &mut i, "--key-alias", inline)?;
                build.key_alias = Some(v.to_string());
            }
            "--key-pass" => {
                let v = value_or_next(args, &mut i, "--key-pass", inline)?;
                build.key_pass = Some(v.to_string());
            }
            "--require-symbol" => {
                let v = value_or_next(args, &mut i, "--require-symbol", inline)?;
                if !v.trim().is_empty() {
                    build.require_symbols.push(v.trim().to_string());
                }
            }
            "--skip-so-check" => {
                reject_inline(flag, inline)?;
                build.skip_so_check = true;
            }
            "--dry-run" => {
                reject_inline(flag, inline)?;
                build.dry_run = true;
            }
            "-s" | "--serial" if is_run => {
                let v = value_or_next(args, &mut i, "--serial", inline)?;
                serial = Some(v.to_string());
            }
            "--activity" if is_run => {
                let v = value_or_next(args, &mut i, "--activity", inline)?;
                activity = Some(v.to_string());
            }
            "--inspect-socket" if is_run => {
                let v = value_or_next(args, &mut i, "--inspect-socket", inline)?;
                inspect_socket = Some(v.to_string());
            }
            "--no-launch" if is_run => {
                reject_inline(flag, inline)?;
                no_launch = true;
            }
            other => {
                return Err(usage_fmt(format_args!(
                    "unknown argument for `{sub_name}`: {other}"
                )));
            }
        }
        i += 1;
    }

    if build.keep_debug_symbols
        && let Some(strip) = build.strip
        && strip != StripMode::None
    {
        return Err(usage_fmt(format_args!(
            "`--keep-debug-symbols` conflicts with `--strip {}`; pass either `--keep-debug-symbols` / `--strip none` or `--strip {}`",
            strip.as_str(),
            strip.as_str()
        )));
    }

    if is_run {
        Ok(Command::Android(AndroidCommand::Run(AndroidRunArgs {
            build,
            serial,
            activity,
            inspect_socket,
            no_launch,
        })))
    } else {
        Ok(Command::Android(AndroidCommand::Build(build)))
    }
}

fn reject_inline(flag: &str, inline: Option<&str>) -> Result<(), CliError> {
    if inline.is_some() {
        return Err(usage_fmt(format_args!("{flag} does not take a value")));
    }
    Ok(())
}

fn parse_positive_u32(flag: &str, value: &str) -> Result<u32, CliError> {
    let parsed = value
        .trim()
        .parse::<u32>()
        .map_err(|_| usage_fmt(format_args!("invalid {flag} '{value}': expected positive integer")))?;
    if parsed == 0 {
        return Err(usage_fmt(format_args!(
            "invalid {flag} '0': expected positive integer"
        )));
    }
    Ok(parsed)
}