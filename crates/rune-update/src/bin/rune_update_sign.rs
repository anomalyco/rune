//! Command-line tool for generating Ed25519 signing keys and building/signing deterministic
//! `schema: 1` `latest.json` update manifests for `rune-update`.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rune_update::model::{Checksum, PatchFormat};
use rune_update::packaging::manifest::{
    DeltaArtifactInput, ManifestBuildInput, TargetArtifactInput, build_and_sign_manifest,
    generate_keypair, sha256_reader,
};
use zeroize::Zeroizing;

const TOP_HELP: &str = "\
Usage: rune-update-sign <command> [options]

Commands:
  keygen    Generate an Ed25519 signing seed and print its public key
  manifest  Hash release artifacts and build a signed schema: 1 manifest

Run `rune-update-sign <command> --help` for subcommand options.
";

const KEYGEN_HELP: &str = "\
Usage: rune-update-sign keygen [--out <seed-file>] [--force]

Options:
  --out, -o <seed-file>  Write base64 Ed25519 seed file (0600 on Unix)
  --force                Atomically replace an existing seed file
  -h, --help             Print this help message
";

const PATCH_SPEC_USAGE: &str = "<target>:<rnpatch-v1|ocpatch-v1>:<from_sha256>=<file>[@<url>]";

const MANIFEST_HELP: &str = "\
Usage: rune-update-sign manifest [options]

Required options:
  --app <slug>                Application identifier slug
  --artifact <name>           Artifact name (e.g. desktop)
  --channel <ch>              Release channel (e.g. stable, dev)
  --version <ver>             Release version string
  --sequence <u64>            Monotonic release sequence number
  --target <key>=<file>[@<url>]
                              Target artifact to hash and include (repeatable)
  --key-env <VAR>             Read base64 Ed25519 signing seed from env var
  --key-file <path>           Read base64 Ed25519 signing seed from file
                              (--key-env and --key-file are mutually exclusive)

Optional options:
  --rollout <1..100>          Staged rollout percentage (default: 100)
  --required                  Mark release as required (bypasses rollout deferral)
  --notes <text>              Inline release notes text
  --notes-file <path>         Read UTF-8 release notes from file
  --patch <target>:<rnpatch-v1|ocpatch-v1>:<from_sha256>=<file>[@<url>]
                              Delta patch artifact to attach (repeatable)
  -o, --out <latest.json>     Write manifest JSON to file (default: stdout)
  -h, --help                  Print this help message
";

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, PartialEq, Eq)]
enum CliError {
    Usage(String),
    Runtime(String),
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(msg) | Self::Runtime(msg) => f.write_str(msg),
        }
    }
}

struct TargetSpec {
    target_key: String,
    file: PathBuf,
    url: String,
}

struct PatchSpec {
    target_key: String,
    format: PatchFormat,
    from_sha256: String,
    file: PathBuf,
    url: String,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut stdout = io::stdout().lock();
    match run_cli(&args, &|k| std::env::var_os(k), &mut stdout) {
        Ok(()) => ExitCode::SUCCESS,
        Err(CliError::Usage(msg)) => {
            drop(writeln!(io::stderr(), "error: {msg}\n"));
            drop(write!(io::stderr(), "{TOP_HELP}"));
            ExitCode::from(2)
        }
        Err(CliError::Runtime(msg)) => {
            drop(writeln!(io::stderr(), "error: {msg}"));
            ExitCode::FAILURE
        }
    }
}

fn run_cli(
    args: &[String],
    env_lookup: &dyn Fn(&str) -> Option<OsString>,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let Some((cmd, rest)) = args.split_first() else {
        return Err(CliError::Usage(
            "missing subcommand (expected 'keygen' or 'manifest')".to_owned(),
        ));
    };
    match cmd.as_str() {
        "-h" | "--help" => write_out(out, TOP_HELP),
        "help" => match rest.first().map(String::as_str) {
            None => write_out(out, TOP_HELP),
            Some("keygen") => write_out(out, KEYGEN_HELP),
            Some("manifest") => write_out(out, MANIFEST_HELP),
            Some(other) => Err(CliError::Usage(format!(
                "unknown subcommand '{other}' (expected 'keygen' or 'manifest')"
            ))),
        },
        "keygen" => run_keygen(rest, out),
        "manifest" => run_manifest(rest, env_lookup, out),
        other => Err(CliError::Usage(format!(
            "unknown subcommand '{other}' (expected 'keygen' or 'manifest')"
        ))),
    }
}

fn run_keygen(args: &[String], out: &mut dyn Write) -> Result<(), CliError> {
    let mut out_path: Option<PathBuf> = None;
    let mut force = false;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "-h" | "--help" => {
                reject_inline(flag, inline)?;
                return write_out(out, KEYGEN_HELP);
            }
            "--out" | "-o" => {
                let val = next_flag_value(args, &mut i, inline, flag)?;
                if val.is_empty() {
                    return Err(CliError::Usage(format!("{flag} path must not be empty")));
                }
                set_once(&mut out_path, PathBuf::from(val), flag)?;
            }
            "--force" => {
                reject_inline(flag, inline)?;
                force = true;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument '{other}' for keygen"
                )));
            }
        }
        i += 1;
    }

    let keypair = generate_keypair().map_err(|e| CliError::Runtime(e.to_string()))?;
    let secret_b64 = keypair.secret_key_base64();
    let pub_hex = keypair.public_key_hex();
    let pub_b64 = keypair.public_key_base64();

    if let Some(ref seed_path) = out_path {
        let mut content = Zeroizing::new(String::with_capacity(secret_b64.len() + 1));
        content.push_str(&secret_b64);
        content.push('\n');
        write_secret_file(seed_path, content.as_bytes(), force)?;
        writeln!(out, "seed_file: {}", seed_path.display())
            .map_err(|e| CliError::Runtime(format!("writing stdout: {e}")))?;
    } else {
        writeln!(out, "secret_key_base64: {}", secret_b64.as_str())
            .map_err(|e| CliError::Runtime(format!("writing stdout: {e}")))?;
    }
    writeln!(out, "public_key_hex: {pub_hex}")
        .map_err(|e| CliError::Runtime(format!("writing stdout: {e}")))?;
    writeln!(out, "public_key_base64: {pub_b64}")
        .map_err(|e| CliError::Runtime(format!("writing stdout: {e}")))?;
    Ok(())
}

fn run_manifest(
    args: &[String],
    env_lookup: &dyn Fn(&str) -> Option<OsString>,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let mut app: Option<String> = None;
    let mut artifact: Option<String> = None;
    let mut channel: Option<String> = None;
    let mut version: Option<String> = None;
    let mut sequence: Option<u64> = None;
    let mut rollout: Option<u8> = None;
    let mut required = false;
    let mut notes_text: Option<String> = None;
    let mut notes_file: Option<PathBuf> = None;
    let mut target_specs: Vec<TargetSpec> = Vec::new();
    let mut patch_specs: Vec<PatchSpec> = Vec::new();
    let mut key_env: Option<String> = None;
    let mut key_file: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "-h" | "--help" => {
                reject_inline(flag, inline)?;
                return write_out(out, MANIFEST_HELP);
            }
            "--app" => {
                let val = next_non_empty(args, &mut i, inline, flag)?;
                set_once(&mut app, val.to_owned(), flag)?;
            }
            "--artifact" => {
                let val = next_non_empty(args, &mut i, inline, flag)?;
                set_once(&mut artifact, val.to_owned(), flag)?;
            }
            "--channel" => {
                let val = next_non_empty(args, &mut i, inline, flag)?;
                set_once(&mut channel, val.to_owned(), flag)?;
            }
            "--version" => {
                let val = next_non_empty(args, &mut i, inline, flag)?;
                set_once(&mut version, val.to_owned(), flag)?;
            }
            "--sequence" => {
                let val = next_flag_value(args, &mut i, inline, flag)?;
                let parsed: u64 = val.parse().map_err(|_| {
                    CliError::Usage(format!(
                        "invalid --sequence '{val}': expected unsigned integer"
                    ))
                })?;
                set_once(&mut sequence, parsed, flag)?;
            }
            "--rollout" => {
                let val = next_flag_value(args, &mut i, inline, flag)?;
                let parsed: u8 = val.parse().map_err(|_| {
                    CliError::Usage(format!(
                        "invalid --rollout '{val}': expected integer in 1..=100"
                    ))
                })?;
                if !(1..=100).contains(&parsed) {
                    return Err(CliError::Usage(format!(
                        "invalid --rollout '{val}': expected integer in 1..=100"
                    )));
                }
                set_once(&mut rollout, parsed, flag)?;
            }
            "--required" => {
                reject_inline(flag, inline)?;
                required = true;
            }
            "--notes" => {
                let val = next_flag_value(args, &mut i, inline, flag)?;
                set_once(&mut notes_text, val.to_owned(), flag)?;
            }
            "--notes-file" => {
                let val = next_non_empty(args, &mut i, inline, flag)?;
                set_once(&mut notes_file, PathBuf::from(val), flag)?;
            }
            "--target" => {
                let val = next_flag_value(args, &mut i, inline, flag)?;
                target_specs.push(parse_target_spec(val)?);
            }
            "--patch" => {
                let val = next_flag_value(args, &mut i, inline, flag)?;
                patch_specs.push(parse_patch_spec(val)?);
            }
            "--key-env" => {
                let val = next_non_empty(args, &mut i, inline, flag)?;
                set_once(&mut key_env, val.to_owned(), flag)?;
            }
            "--key-file" => {
                let val = next_non_empty(args, &mut i, inline, flag)?;
                set_once(&mut key_file, PathBuf::from(val), flag)?;
            }
            "-o" | "--out" | "--output" => {
                let val = next_non_empty(args, &mut i, inline, flag)?;
                set_once(&mut out_path, PathBuf::from(val), flag)?;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument '{other}' for manifest"
                )));
            }
        }
        i += 1;
    }

    let app = require_opt(app, "--app")?;
    let artifact = require_opt(artifact, "--artifact")?;
    let channel = require_opt(channel, "--channel")?;
    let version = require_opt(version, "--version")?;
    let sequence = require_opt(sequence, "--sequence")?;
    if target_specs.is_empty() {
        return Err(CliError::Usage(
            "at least one --target <key>=<file>[@<url>] is required".to_owned(),
        ));
    }

    let notes = match (notes_text, notes_file) {
        (Some(_), Some(_)) => {
            return Err(CliError::Usage(
                "--notes and --notes-file are mutually exclusive".to_owned(),
            ));
        }
        (Some(text), None) => Some(text),
        (None, Some(path)) => Some(std::fs::read_to_string(&path).map_err(|e| {
            CliError::Runtime(format!("reading --notes-file '{}': {e}", path.display()))
        })?),
        (None, None) => None,
    };

    let signing_seed = load_signing_seed(key_env.as_deref(), key_file.as_deref(), env_lookup)?;

    let mut target_index = HashMap::with_capacity(target_specs.len());
    let mut targets = Vec::with_capacity(target_specs.len());
    for spec in target_specs {
        if target_index.contains_key(&spec.target_key) {
            return Err(CliError::Usage(format!(
                "duplicate --target key '{}'",
                spec.target_key
            )));
        }
        let (size, checksum) = hash_artifact_file(&spec.file)?;
        let idx = targets.len();
        target_index.insert(spec.target_key.clone(), idx);
        targets.push(TargetArtifactInput {
            target_key: spec.target_key,
            url: spec.url,
            size,
            checksum,
            patches: Vec::new(),
        });
    }

    for patch in patch_specs {
        let Some(&idx) = target_index.get(&patch.target_key) else {
            return Err(CliError::Usage(format!(
                "--patch references unknown target '{}' (specify --target {}=<file> first)",
                patch.target_key, patch.target_key
            )));
        };
        let (size, checksum) = hash_artifact_file(&patch.file)?;
        targets[idx].patches.push(DeltaArtifactInput {
            format: patch.format,
            url: patch.url,
            size,
            checksum,
            from_sha256: patch.from_sha256,
            to_sha256: None,
        });
    }

    let input = ManifestBuildInput {
        app,
        artifact,
        channel,
        sequence,
        version,
        rollout_percent: rollout.unwrap_or(100),
        required,
        notes,
        targets,
    };
    let signing_key: &[u8; 32] = &signing_seed;
    let manifest_json = build_and_sign_manifest(&input, Some(signing_key))
        .map_err(|e| CliError::Runtime(e.to_string()))?;

    if let Some(ref dest) = out_path {
        write_atomic_file(dest, manifest_json.as_bytes(), false, "manifest file")?;
    } else {
        write_out(out, &manifest_json)?;
    }
    Ok(())
}

fn load_signing_seed(
    key_env: Option<&str>,
    key_file: Option<&Path>,
    env_lookup: &dyn Fn(&str) -> Option<OsString>,
) -> Result<Zeroizing<[u8; 32]>, CliError> {
    match (key_env, key_file) {
        (Some(_), Some(_)) => Err(CliError::Usage(
            "--key-env and --key-file are mutually exclusive".to_owned(),
        )),
        (None, None) => Err(CliError::Usage(
            "missing signing key: pass either --key-env <VAR> or --key-file <path>".to_owned(),
        )),
        (Some(var), None) => {
            let os_val = env_lookup(var).ok_or_else(|| {
                CliError::Runtime(format!(
                    "signing key environment variable '{var}' is not set"
                ))
            })?;
            let raw = Zeroizing::new(os_val.into_string().map_err(|_| {
                CliError::Runtime(format!(
                    "signing key environment variable '{var}' is not valid UTF-8"
                ))
            })?);
            decode_secret_seed_base64(&raw, &format!("environment variable '{var}'"))
        }
        (None, Some(path)) => {
            let raw = Zeroizing::new(std::fs::read_to_string(path).map_err(|e| {
                CliError::Runtime(format!(
                    "reading signing key file '{}': {e}",
                    path.display()
                ))
            })?);
            decode_secret_seed_base64(&raw, &format!("file '{}'", path.display()))
        }
    }
}

fn decode_secret_seed_base64(
    raw: &str,
    source_label: &str,
) -> Result<Zeroizing<[u8; 32]>, CliError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliError::Runtime(format!(
            "signing key from {source_label} is empty"
        )));
    }
    let decoded = Zeroizing::new(STANDARD.decode(trimmed).map_err(|_| {
        CliError::Runtime(format!(
            "signing key from {source_label} is not valid standard base64"
        ))
    })?);
    if decoded.len() != 32 {
        return Err(CliError::Runtime(format!(
            "signing key from {source_label} must decode to 32 bytes, got {}",
            decoded.len()
        )));
    }
    let mut seed = Zeroizing::new([0u8; 32]);
    seed.copy_from_slice(&decoded);
    Ok(seed)
}

fn hash_artifact_file(path: &Path) -> Result<(u64, Checksum), CliError> {
    let mut file = File::open(path)
        .map_err(|e| CliError::Runtime(format!("opening artifact '{}': {e}", path.display())))?;
    sha256_reader(&mut file)
        .map_err(|e| CliError::Runtime(format!("hashing artifact '{}': {e}", path.display())))
}

fn split_file_and_url(rhs: &str, flag_label: &str) -> Result<(PathBuf, String), CliError> {
    if rhs.is_empty() {
        return Err(CliError::Usage(format!(
            "{flag_label} requires a file path after '='"
        )));
    }
    let (file_str, explicit_url) = if let Some((before, after)) = rhs.rsplit_once('@') {
        if before.is_empty() || after.is_empty() {
            return Err(CliError::Usage(format!(
                "invalid {flag_label} file[@url] specification '{rhs}'"
            )));
        }
        if Path::new(rhs).is_file() && !Path::new(before).is_file() {
            (rhs, None)
        } else {
            (before, Some(after))
        }
    } else {
        (rhs, None)
    };

    let file = PathBuf::from(file_str);
    let url = match explicit_url {
        Some(u) => {
            if u.trim().is_empty() {
                return Err(CliError::Usage(format!(
                    "{flag_label} URL after '@' must not be empty"
                )));
            }
            u.to_owned()
        }
        None => file
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| {
                CliError::Usage(format!(
                    "cannot derive UTF-8 filename URL from '{}'; specify explicit @<url>",
                    file.display()
                ))
            })?,
    };
    Ok((file, url))
}

fn parse_target_spec(raw: &str) -> Result<TargetSpec, CliError> {
    let Some((target_key, rhs)) = raw.split_once('=') else {
        return Err(CliError::Usage(format!(
            "invalid --target '{raw}': expected <key>=<file>[@<url>]"
        )));
    };
    let target_key = target_key.trim();
    if target_key.is_empty() {
        return Err(CliError::Usage(format!(
            "invalid --target '{raw}': target key must not be empty"
        )));
    }
    let (file, url) = split_file_and_url(rhs, "--target")?;
    Ok(TargetSpec {
        target_key: target_key.to_owned(),
        file,
        url,
    })
}

fn parse_patch_spec(raw: &str) -> Result<PatchSpec, CliError> {
    let Some((lhs, rhs)) = raw.split_once('=') else {
        return Err(CliError::Usage(format!(
            "invalid --patch '{raw}': expected {PATCH_SPEC_USAGE}"
        )));
    };
    let Some((target_key, rest)) = lhs.split_once(':') else {
        return Err(CliError::Usage(format!(
            "invalid --patch '{raw}': expected {PATCH_SPEC_USAGE}"
        )));
    };
    let Some((format_str, from_sha256)) = rest.split_once(':') else {
        return Err(CliError::Usage(format!(
            "invalid --patch '{raw}': expected {PATCH_SPEC_USAGE}"
        )));
    };
    let target_key = target_key.trim();
    if target_key.is_empty() {
        return Err(CliError::Usage(format!(
            "invalid --patch '{raw}': target key must not be empty"
        )));
    }
    let format = PatchFormat::from_format_name(format_str).ok_or_else(|| {
        CliError::Usage(format!(
            "invalid --patch format '{format_str}': expected 'rnpatch-v1' or 'ocpatch-v1'"
        ))
    })?;
    let from_hex = Checksum::from_hex_sha256(from_sha256)
        .map_err(|e| CliError::Usage(format!("invalid --patch from_sha256: {e}")))?
        .to_hex();
    let (file, url) = split_file_and_url(rhs, "--patch")?;
    Ok(PatchSpec {
        target_key: target_key.to_owned(),
        format,
        from_sha256: from_hex,
        file,
        url,
    })
}

fn split_flag(arg: &str) -> (&str, Option<&str>) {
    if arg.starts_with("--") {
        if let Some((k, v)) = arg.split_once('=') {
            return (k, Some(v));
        }
    } else if let Some(rest) = arg.strip_prefix("-o=") {
        return ("-o", Some(rest));
    }
    (arg, None)
}

fn reject_inline(flag: &str, inline: Option<&str>) -> Result<(), CliError> {
    if inline.is_some() {
        return Err(CliError::Usage(format!("unexpected value for {flag}")));
    }
    Ok(())
}

fn next_flag_value<'a>(
    args: &'a [String],
    idx: &mut usize,
    inline: Option<&'a str>,
    flag: &str,
) -> Result<&'a str, CliError> {
    if let Some(val) = inline {
        return Ok(val);
    }
    *idx += 1;
    args.get(*idx)
        .map(String::as_str)
        .ok_or_else(|| CliError::Usage(format!("missing value for {flag}")))
}

fn next_non_empty<'a>(
    args: &'a [String],
    idx: &mut usize,
    inline: Option<&'a str>,
    flag: &str,
) -> Result<&'a str, CliError> {
    let val = next_flag_value(args, idx, inline, flag)?;
    if val.trim().is_empty() {
        return Err(CliError::Usage(format!("{flag} value must not be empty")));
    }
    Ok(val)
}

fn set_once<T>(slot: &mut Option<T>, value: T, flag: &str) -> Result<(), CliError> {
    if slot.is_some() {
        return Err(CliError::Usage(format!("duplicate {flag} option")));
    }
    *slot = Some(value);
    Ok(())
}

fn require_opt<T>(slot: Option<T>, flag: &str) -> Result<T, CliError> {
    slot.ok_or_else(|| CliError::Usage(format!("missing required {flag} option")))
}

fn write_out(out: &mut dyn Write, text: &str) -> Result<(), CliError> {
    out.write_all(text.as_bytes())
        .map_err(|e| CliError::Runtime(format!("writing stdout: {e}")))
}

fn sibling_temp_path(dest: &Path) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "rune-update-sign".to_owned());
    let tmp_name = format!(".{file_name}.tmp.{pid}.{seq}");
    match dest.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
        _ => PathBuf::from(tmp_name),
    }
}

fn ensure_parent_dir(path: &Path) -> Result<(), CliError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| {
            CliError::Runtime(format!(
                "creating parent directory '{}': {e}",
                parent.display()
            ))
        })?;
    }
    Ok(())
}

#[cfg_attr(not(unix), allow(unused_variables))]
fn open_create_new_file(path: &Path, restricted: bool) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        if restricted {
            opts.mode(0o600);
        }
    }
    opts.open(path)
}

fn write_and_sync(file: &mut File, bytes: &[u8]) -> io::Result<()> {
    file.write_all(bytes)?;
    file.sync_all()
}

fn write_secret_file(dest: &Path, bytes: &[u8], force: bool) -> Result<(), CliError> {
    ensure_parent_dir(dest)?;
    if !force {
        let mut file = open_create_new_file(dest, true).map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                CliError::Runtime(format!(
                    "refusing to overwrite existing seed file '{}' (pass --force to overwrite)",
                    dest.display()
                ))
            } else {
                CliError::Runtime(format!("creating seed file '{}': {e}", dest.display()))
            }
        })?;
        if let Err(e) = write_and_sync(&mut file, bytes) {
            drop(file);
            drop(std::fs::remove_file(dest));
            return Err(CliError::Runtime(format!(
                "writing seed file '{}': {e}",
                dest.display()
            )));
        }
        return Ok(());
    }
    write_atomic_file(dest, bytes, true, "seed file")
}

fn write_atomic_file(
    dest: &Path,
    bytes: &[u8],
    restricted: bool,
    label: &str,
) -> Result<(), CliError> {
    ensure_parent_dir(dest)?;
    let tmp = sibling_temp_path(dest);
    let mut file = open_create_new_file(&tmp, restricted).map_err(|e| {
        CliError::Runtime(format!(
            "creating temporary {label} '{}': {e}",
            tmp.display()
        ))
    })?;
    if let Err(e) = write_and_sync(&mut file, bytes) {
        drop(file);
        drop(std::fs::remove_file(&tmp));
        return Err(CliError::Runtime(format!(
            "writing temporary {label} '{}': {e}",
            tmp.display()
        )));
    }
    drop(file);
    if let Err(e) = std::fs::rename(&tmp, dest) {
        drop(std::fs::remove_file(&tmp));
        return Err(CliError::Runtime(format!(
            "renaming temporary {label} '{}' to '{}': {e}",
            tmp.display(),
            dest.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use rune_update::feed::{CheckCtx, FeedOutcome, StaticJsonFeed};
    use rune_update::model::{
        BuildChannel, InstallKind, LinuxPkgKind, TargetArch, TargetOs, TargetPlatform,
        UpdateErrorKind,
    };
    use rune_update::packaging::manifest::{Ed25519Keypair, sha256_checksum};
    use rune_update::transport::{HttpRequest, HttpResponse, Transport, TransportError};
    use rune_update::trust::{PatchSigningMeta, SignatureMode, TargetSigningMeta, TrustPolicy};

    struct UnusedTransport;

    impl Transport for UnusedTransport {
        fn get(&self, _req: &HttpRequest) -> Result<HttpResponse, TransportError> {
            Err(TransportError::Network(
                "unexpected network request".to_owned(),
            ))
        }
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "rune-update-sign-test-{tag}-{}-{seq}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("create temp test dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            drop(std::fs::remove_dir_all(&self.0));
        }
    }

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_owned()).collect()
    }

    fn no_env(_: &str) -> Option<OsString> {
        None
    }

    fn parse_kv_line<'a>(stdout: &'a str, key: &str) -> &'a str {
        let prefix = format!("{key}: ");
        stdout
            .lines()
            .find_map(|line| line.strip_prefix(&prefix))
            .unwrap_or_else(|| panic!("missing '{key}: ' in stdout:\n{stdout}"))
    }

    fn decode_pubkey_b64(b64: &str) -> [u8; 32] {
        let bytes = STANDARD.decode(b64.trim()).expect("valid pubkey base64");
        bytes.try_into().expect("32-byte pubkey")
    }

    fn platform(os: TargetOs, arch: TargetArch) -> TargetPlatform {
        let install = match os {
            TargetOs::Macos => InstallKind::MacosApp,
            TargetOs::Windows => InstallKind::WindowsBundle,
            TargetOs::Linux => InstallKind::Linux(LinuxPkgKind::AppImage),
        };
        TargetPlatform { os, arch, install }
    }

    #[test]
    fn keygen_writes_restricted_seed_refuses_overwrite_and_supports_force() {
        let dir = TempDir::new("keygen");
        let seed_path = dir.path().join("keys").join("release.seed");

        let mut buf = Vec::new();
        run_cli(
            &s(&["keygen", "--out", seed_path.to_str().unwrap()]),
            &no_env,
            &mut buf,
        )
        .expect("keygen --out");
        let stdout = String::from_utf8(buf).unwrap();
        assert!(!stdout.contains("secret_key_base64:"));
        let pub_hex = parse_kv_line(&stdout, "public_key_hex");
        let pub_b64 = parse_kv_line(&stdout, "public_key_base64");
        let seed_contents = std::fs::read_to_string(&seed_path).expect("read seed file");
        assert!(!stdout.contains(seed_contents.trim()));

        let decoded_seed = decode_secret_seed_base64(&seed_contents, "test").unwrap();
        let kp = Ed25519Keypair::from_secret(decoded_seed);
        assert_eq!(kp.public_key_hex(), pub_hex);
        assert_eq!(kp.public_key_base64(), pub_b64);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&seed_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Without --force, existing seed file must not be overwritten.
        let mut buf2 = Vec::new();
        let err = run_cli(
            &s(&["keygen", "--out", seed_path.to_str().unwrap()]),
            &no_env,
            &mut buf2,
        )
        .expect_err("must refuse overwriting existing seed without --force");
        assert!(matches!(err, CliError::Runtime(_)));
        assert_eq!(std::fs::read_to_string(&seed_path).unwrap(), seed_contents);

        // With --force, atomic replacement writes a fresh seed.
        let mut buf3 = Vec::new();
        run_cli(
            &s(&["keygen", "--out", seed_path.to_str().unwrap(), "--force"]),
            &no_env,
            &mut buf3,
        )
        .expect("keygen --force");
        let new_seed = std::fs::read_to_string(&seed_path).unwrap();
        assert_ne!(new_seed, seed_contents);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&seed_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Without --out, secret + public key hex/base64 are printed.
        let mut buf4 = Vec::new();
        run_cli(&s(&["keygen"]), &no_env, &mut buf4).expect("keygen stdout");
        let out4 = String::from_utf8(buf4).unwrap();
        let sec4 = parse_kv_line(&out4, "secret_key_base64");
        let kp4 = Ed25519Keypair::from_secret(decode_secret_seed_base64(sec4, "stdout").unwrap());
        assert_eq!(kp4.public_key_hex(), parse_kv_line(&out4, "public_key_hex"));
        assert_eq!(
            kp4.public_key_base64(),
            parse_kv_line(&out4, "public_key_base64")
        );
    }

    #[test]
    fn keygen_manifest_static_json_feed_strict_roundtrip_with_patches_and_notes_file() {
        let dir = TempDir::new("roundtrip");
        let seed_path = dir.path().join("signing.seed");
        let mut key_out = Vec::new();
        run_cli(
            &s(&["keygen", "--out", seed_path.to_str().unwrap()]),
            &no_env,
            &mut key_out,
        )
        .expect("keygen");
        let key_stdout = String::from_utf8(key_out).unwrap();
        let pubkey = decode_pubkey_b64(parse_kv_line(&key_stdout, "public_key_base64"));

        // Multi-chunk (> 128 KiB) macOS artifact exercises 64 KiB streaming in sha256_reader.
        let mac_bytes: Vec<u8> = (0..150_000usize).map(|i| ((i * 31) % 251) as u8).collect();
        let win_bytes = b"windows-release-archive-2.1.0-payload-bytes".to_vec();
        let rn_patch_bytes = b"RNPATCH1-delta-payload-bytes-for-1.0.0".to_vec();
        let oc_patch_bytes = b"OCPTCH01-delta-payload-bytes-for-0.9.0".to_vec();

        let mac_path = dir.path().join("rune-demo-2.1.0-darwin-aarch64.tar.zst");
        let win_path = dir.path().join("rune-demo-2.1.0-windows-x86_64.tar.zst");
        let rn_patch_path = dir.path().join("1.0.0-to-2.1.0.rnpatch");
        let oc_patch_path = dir.path().join("0.9.0-to-2.1.0.ocpatch");
        let notes_path = dir.path().join("RELEASE_NOTES.md");
        let manifest_path = dir.path().join("out").join("latest.json");

        std::fs::write(&mac_path, &mac_bytes).unwrap();
        std::fs::write(&win_path, &win_bytes).unwrap();
        std::fs::write(&rn_patch_path, &rn_patch_bytes).unwrap();
        std::fs::write(&oc_patch_path, &oc_patch_bytes).unwrap();
        std::fs::write(&notes_path, "## 2.1.0\n- Signed manifest CLI").unwrap();

        let from_rn = sha256_checksum(b"installed-1.0.0-bundle").to_hex();
        let from_oc = sha256_checksum(b"installed-0.9.0-bundle").to_hex();

        let mac_target_arg = format!(
            "darwin-aarch64={}@releases/mac-2.1.0.tar.zst",
            mac_path.display()
        );
        let win_target_arg = format!("windows-x86_64={}", win_path.display());
        let rn_patch_arg = format!(
            "darwin-aarch64:rnpatch-v1:{from_rn}={}@deltas/1.0.0-to-2.1.0.rnpatch",
            rn_patch_path.display()
        );
        let oc_patch_arg = format!(
            "darwin-aarch64:ocpatch-v1:{from_oc}={}",
            oc_patch_path.display()
        );

        let mut stdout = Vec::new();
        run_cli(
            &s(&[
                "manifest",
                "--app",
                "rune-demo",
                "--artifact",
                "desktop",
                "--channel",
                "stable",
                "--version",
                "2.1.0",
                "--sequence",
                "42",
                "--rollout",
                "25",
                "--required",
                "--notes-file",
                notes_path.to_str().unwrap(),
                "--patch",
                &rn_patch_arg,
                "--target",
                &mac_target_arg,
                "--target",
                &win_target_arg,
                "--patch",
                &oc_patch_arg,
                "--key-file",
                seed_path.to_str().unwrap(),
                "-o",
                manifest_path.to_str().unwrap(),
            ]),
            &no_env,
            &mut stdout,
        )
        .expect("manifest build and sign");
        assert!(stdout.is_empty());

        let json = std::fs::read_to_string(&manifest_path).expect("read latest.json");
        let feed = StaticJsonFeed::new("https://releases.example.test/latest.json")
            .with_expected_identity("rune-demo", "desktop", "stable")
            .with_require_rollout_percent(true);
        let transport = UnusedTransport;
        let trust = TrustPolicy {
            ed25519_public_keys: vec![pubkey],
            signature_mode: SignatureMode::Required,
            enforce_monotonic_sequence: true,
            ..TrustPolicy::default()
        };

        // Bucket 99 still receives the update because --required was set.
        let mac_ctx = CheckCtx {
            transport: &transport,
            platform: platform(TargetOs::Macos, TargetArch::Aarch64),
            current_version: "1.0.0",
            installed_sha256: Some(&from_rn),
            build_channel: BuildChannel::Stable,
            feed_channel: "stable",
            rollout_bucket: 99,
            preferred_targets: &[],
            cache: None,
        };
        let FeedOutcome::Available(cand) = feed.parse_body(&json, &mac_ctx, false).unwrap() else {
            panic!("expected Available macOS candidate");
        };
        assert_eq!(cand.offer.version, "2.1.0");
        assert_eq!(cand.offer.sequence, Some(42));
        assert_eq!(cand.rollout_percent, 25);
        assert!(cand.required);
        assert_eq!(
            cand.offer.notes.as_deref(),
            Some("## 2.1.0\n- Signed manifest CLI")
        );

        let payload = cand.offer.payload.as_ref().unwrap();
        assert_eq!(
            payload.url,
            "https://releases.example.test/releases/mac-2.1.0.tar.zst"
        );
        assert_eq!(payload.size, mac_bytes.len() as u64);
        assert_eq!(payload.checksum, sha256_checksum(&mac_bytes));
        assert_eq!(payload.deltas.len(), 2);

        let seq_state = trust
            .verify_target(
                TargetSigningMeta {
                    app: &cand.app,
                    artifact: &cand.artifact,
                    channel: &cand.channel,
                    sequence: cand.offer.sequence.unwrap(),
                    version: &cand.offer.version,
                    target_key: &cand.target_key,
                    size: payload.size,
                    checksum: payload.checksum,
                },
                payload.signature.as_deref(),
                None,
            )
            .expect("macOS target Ed25519 signature must verify")
            .unwrap();
        assert_eq!(seq_state.last_sequence, 42);

        for delta in &payload.deltas {
            trust
                .verify_patch(
                    PatchSigningMeta {
                        app: &cand.app,
                        artifact: &cand.artifact,
                        channel: &cand.channel,
                        sequence: cand.offer.sequence.unwrap(),
                        version: &cand.offer.version,
                        target_key: &cand.target_key,
                        patch_format: delta.format,
                        from_sha256: &delta.from_sha256,
                        target_sha256: &delta.to_sha256,
                        patch_size: delta.size,
                        patch_checksum: delta.checksum,
                    },
                    delta.signature.as_deref(),
                )
                .expect("delta patch Ed25519 signature must verify");
        }
        assert!(payload.deltas.iter().any(|d| {
            d.format == PatchFormat::RunePatchV1
                && d.url == "https://releases.example.test/deltas/1.0.0-to-2.1.0.rnpatch"
                && d.checksum == sha256_checksum(&rn_patch_bytes)
        }));
        assert!(payload.deltas.iter().any(|d| {
            d.format == PatchFormat::OcPatchV1
                && d.url == "https://releases.example.test/0.9.0-to-2.1.0.ocpatch"
                && d.checksum == sha256_checksum(&oc_patch_bytes)
        }));

        // Windows target exercises default filename URL and verifies cleanly too.
        let win_ctx = CheckCtx {
            transport: &transport,
            platform: platform(TargetOs::Windows, TargetArch::X86_64),
            current_version: "1.0.0",
            installed_sha256: None,
            build_channel: BuildChannel::Stable,
            feed_channel: "stable",
            rollout_bucket: 99,
            preferred_targets: &[],
            cache: None,
        };
        let FeedOutcome::Available(win_cand) = feed.parse_body(&json, &win_ctx, false).unwrap()
        else {
            panic!("expected Available Windows candidate");
        };
        let win_pl = win_cand.offer.payload.as_ref().unwrap();
        assert_eq!(
            win_pl.url,
            "https://releases.example.test/rune-demo-2.1.0-windows-x86_64.tar.zst"
        );
        assert_eq!(win_pl.checksum, sha256_checksum(&win_bytes));
        trust
            .verify_target(
                TargetSigningMeta {
                    app: &win_cand.app,
                    artifact: &win_cand.artifact,
                    channel: &win_cand.channel,
                    sequence: win_cand.offer.sequence.unwrap(),
                    version: &win_cand.offer.version,
                    target_key: &win_cand.target_key,
                    size: win_pl.size,
                    checksum: win_pl.checksum,
                },
                win_pl.signature.as_deref(),
                None,
            )
            .expect("Windows target signature must verify");

        // Tampering with a signed size must fail verification.
        let tampered = json.replace(
            &format!("\"size\": {}", mac_bytes.len()),
            &format!("\"size\": {}", mac_bytes.len() + 1),
        );
        let FeedOutcome::Available(bad) = feed.parse_body(&tampered, &mac_ctx, false).unwrap()
        else {
            panic!("expected tampered candidate");
        };
        let bad_pl = bad.offer.payload.as_ref().unwrap();
        let err = trust
            .verify_target(
                TargetSigningMeta {
                    app: &bad.app,
                    artifact: &bad.artifact,
                    channel: &bad.channel,
                    sequence: bad.offer.sequence.unwrap(),
                    version: &bad.offer.version,
                    target_key: &bad.target_key,
                    size: bad_pl.size,
                    checksum: bad_pl.checksum,
                },
                bad_pl.signature.as_deref(),
                None,
            )
            .expect_err("tampered size must fail signature verification");
        assert!(matches!(err.kind(), UpdateErrorKind::Verification(_)));
    }

    #[test]
    fn manifest_key_env_stdout_and_rollout_deferral() {
        let dir = TempDir::new("env");
        let mut key_out = Vec::new();
        run_cli(&s(&["keygen"]), &no_env, &mut key_out).unwrap();
        let key_stdout = String::from_utf8(key_out).unwrap();
        let secret_b64 = parse_kv_line(&key_stdout, "secret_key_base64").to_owned();
        let pubkey = decode_pubkey_b64(parse_kv_line(&key_stdout, "public_key_base64"));

        let bin_path = dir.path().join("rune-demo-1.5.0-linux-x86_64.AppImage");
        std::fs::write(&bin_path, b"linux-appimage-payload").unwrap();

        let env_lookup = |var: &str| {
            if var == "RUNE_SIGN_KEY" {
                Some(OsString::from(secret_b64.as_str()))
            } else {
                None
            }
        };
        let target_arg = format!("linux-x86_64={}", bin_path.display());
        let mut out = Vec::new();
        run_cli(
            &s(&[
                "manifest",
                "--app=rune-demo",
                "--artifact=desktop",
                "--channel=beta",
                "--version=1.5.0",
                "--sequence=9",
                "--rollout=20",
                "--notes=Inline notes",
                &format!("--target={target_arg}"),
                "--key-env=RUNE_SIGN_KEY",
            ]),
            &env_lookup,
            &mut out,
        )
        .expect("manifest via --key-env to stdout");
        let json = String::from_utf8(out).unwrap();

        let feed = StaticJsonFeed::new("https://releases.example.test/beta/latest.json")
            .with_expected_identity("rune-demo", "desktop", "beta");
        let transport = UnusedTransport;
        let deferred_ctx = CheckCtx {
            transport: &transport,
            platform: platform(TargetOs::Linux, TargetArch::X86_64),
            current_version: "1.4.0",
            installed_sha256: None,
            build_channel: BuildChannel::Beta,
            feed_channel: "beta",
            rollout_bucket: 50,
            preferred_targets: &[],
            cache: None,
        };
        assert_eq!(
            feed.parse_body(&json, &deferred_ctx, false).unwrap(),
            FeedOutcome::RolloutDeferred {
                version: "1.5.0".to_owned()
            }
        );

        let eligible_ctx = CheckCtx {
            rollout_bucket: 10,
            ..deferred_ctx
        };
        let FeedOutcome::Available(cand) = feed.parse_body(&json, &eligible_ctx, false).unwrap()
        else {
            panic!("expected Available candidate inside rollout bucket");
        };
        assert_eq!(cand.offer.notes.as_deref(), Some("Inline notes"));
        assert!(!cand.required);
        assert_eq!(cand.rollout_percent, 20);
        let pl = cand.offer.payload.as_ref().unwrap();
        let trust = TrustPolicy {
            ed25519_public_keys: vec![pubkey],
            signature_mode: SignatureMode::Required,
            ..TrustPolicy::default()
        };
        trust
            .verify_target(
                TargetSigningMeta {
                    app: &cand.app,
                    artifact: &cand.artifact,
                    channel: &cand.channel,
                    sequence: cand.offer.sequence.unwrap(),
                    version: &cand.offer.version,
                    target_key: &cand.target_key,
                    size: pl.size,
                    checksum: pl.checksum,
                },
                pl.signature.as_deref(),
                None,
            )
            .expect("env-signed manifest verifies");
    }

    #[test]
    fn help_and_error_handling_for_invalid_args_and_keys() {
        let dir = TempDir::new("errors");
        let artifact = dir.path().join("app.tar.zst");
        std::fs::write(&artifact, b"artifact-bytes").unwrap();
        let seed_path = dir.path().join("good.seed");
        let mut key_out = Vec::new();
        run_cli(
            &s(&["keygen", "--out", seed_path.to_str().unwrap()]),
            &no_env,
            &mut key_out,
        )
        .unwrap();

        for help_args in [
            s(&["--help"]),
            s(&["-h"]),
            s(&["help"]),
            s(&["keygen", "--help"]),
            s(&["manifest", "--help"]),
            s(&["help", "manifest"]),
        ] {
            let mut out = Vec::new();
            run_cli(&help_args, &no_env, &mut out).expect("help succeeds");
            assert!(String::from_utf8(out).unwrap().contains("Usage:"));
        }

        let target = format!("linux-x86_64={}", artifact.display());
        let seed = seed_path.to_str().unwrap();
        let good_sha = sha256_checksum(b"old").to_hex();

        let bad_cases = [
            s(&[]),
            s(&["bogus"]),
            s(&["manifest", "--app", "a"]),
            s(&[
                "manifest",
                "--app",
                "a",
                "--artifact",
                "b",
                "--channel",
                "c",
                "--version",
                "1.0.0",
                "--sequence",
                "not-a-num",
                "--target",
                &target,
                "--key-file",
                seed,
            ]),
            s(&[
                "manifest",
                "--app",
                "a",
                "--artifact",
                "b",
                "--channel",
                "c",
                "--version",
                "1.0.0",
                "--sequence",
                "1",
                "--rollout",
                "0",
                "--target",
                &target,
                "--key-file",
                seed,
            ]),
            s(&[
                "manifest",
                "--app",
                "a",
                "--artifact",
                "b",
                "--channel",
                "c",
                "--version",
                "1.0.0",
                "--sequence",
                "1",
                "--rollout",
                "101",
                "--target",
                &target,
                "--key-file",
                seed,
            ]),
            s(&[
                "manifest",
                "--app",
                "a",
                "--artifact",
                "b",
                "--channel",
                "c",
                "--version",
                "1.0.0",
                "--sequence",
                "1",
                "--notes",
                "a",
                "--notes-file",
                seed,
                "--target",
                &target,
                "--key-file",
                seed,
            ]),
            s(&[
                "manifest",
                "--app",
                "a",
                "--artifact",
                "b",
                "--channel",
                "c",
                "--version",
                "1.0.0",
                "--sequence",
                "1",
                "--target",
                &target,
            ]),
            s(&[
                "manifest",
                "--app",
                "a",
                "--artifact",
                "b",
                "--channel",
                "c",
                "--version",
                "1.0.0",
                "--sequence",
                "1",
                "--target",
                &target,
                "--key-env",
                "K",
                "--key-file",
                seed,
            ]),
            s(&[
                "manifest",
                "--app",
                "a",
                "--artifact",
                "b",
                "--channel",
                "c",
                "--version",
                "1.0.0",
                "--sequence",
                "1",
                "--target",
                &target,
                "--key-env",
                "MISSING_KEY_VAR",
            ]),
            s(&[
                "manifest",
                "--app",
                "a",
                "--artifact",
                "b",
                "--channel",
                "c",
                "--version",
                "1.0.0",
                "--sequence",
                "1",
                "--target",
                "no-equals-sign",
                "--key-file",
                seed,
            ]),
            s(&[
                "manifest",
                "--app",
                "a",
                "--artifact",
                "b",
                "--channel",
                "c",
                "--version",
                "1.0.0",
                "--sequence",
                "1",
                "--target",
                &target,
                "--target",
                &target,
                "--key-file",
                seed,
            ]),
            s(&[
                "manifest",
                "--app",
                "a",
                "--artifact",
                "b",
                "--channel",
                "c",
                "--version",
                "1.0.0",
                "--sequence",
                "1",
                "--target",
                &target,
                "--patch",
                &format!("linux-x86_64:badfmt:{good_sha}={}", artifact.display()),
                "--key-file",
                seed,
            ]),
            s(&[
                "manifest",
                "--app",
                "a",
                "--artifact",
                "b",
                "--channel",
                "c",
                "--version",
                "1.0.0",
                "--sequence",
                "1",
                "--target",
                &target,
                "--patch",
                &format!(
                    "darwin-aarch64:rnpatch-v1:{good_sha}={}",
                    artifact.display()
                ),
                "--key-file",
                seed,
            ]),
        ];
        for case in &bad_cases {
            let mut out = Vec::new();
            assert!(
                run_cli(case, &no_env, &mut out).is_err(),
                "expected failure for args: {case:?}"
            );
        }

        // Malformed key error must never echo secret material.
        let secret_sentinel = "SUPER_SECRET_INVALID_KEY_VALUE!!!";
        let bad_env = |_: &str| Some(OsString::from(secret_sentinel));
        let mut out = Vec::new();
        let err = run_cli(
            &s(&[
                "manifest",
                "--app",
                "a",
                "--artifact",
                "b",
                "--channel",
                "c",
                "--version",
                "1.0.0",
                "--sequence",
                "1",
                "--target",
                &target,
                "--key-env",
                "BAD_KEY",
            ]),
            &bad_env,
            &mut out,
        )
        .expect_err("malformed key must fail");
        assert!(!err.to_string().contains(secret_sentinel));
    }
}
