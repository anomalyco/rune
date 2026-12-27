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

use rune_base64::STANDARD;
use rune_update::feed::MAX_MANIFEST_BYTES;
use rune_update::model::{Checksum, PatchFormat};
use rune_update::packaging::bundle_receipt::{
    FromBundleSpec, ingest_bundle_specs, parse_from_bundle_spec,
};
use rune_update::packaging::manifest::{
    DeltaArtifactInput, ManifestBuildInput, TargetArtifactInput, build_and_sign_manifest,
    generate_keypair, sha256_reader,
};
use rune_update::zeroize::Zeroizing;

const TOP_HELP: &str = "\
Usage: rune-update-sign <command> [options]

Commands:
  keygen    Generate an Ed25519 signing seed and print its public key
  manifest  Hash release artifacts and build a signed schema: 1 manifest
  publish   Upload release files first, verify them, and switch the manifest last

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
  --from-bundle <path>[@<url-base>]
                              Ingest <stem>.bundle.json artifacts (repeatable)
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
        return Err(CliError::Usage("missing subcommand (expected 'keygen', 'manifest', or 'publish')".to_owned()));
    };
    match cmd.as_str() {
        "-h" | "--help" => write_out(out, TOP_HELP),
        "help" => match rest.first().map(String::as_str) {
            None => write_out(out, TOP_HELP),
            Some("keygen") => write_out(out, KEYGEN_HELP),
            Some("manifest") => write_out(out, MANIFEST_HELP),
            Some("publish") => write_out(out, publish::PUBLISH_HELP),
            Some(other) => Err(CliError::Usage(format!("unknown subcommand '{other}' (expected 'keygen', 'manifest', or 'publish')"))),
        },
        "keygen" => run_keygen(rest, out),
        "manifest" => run_manifest(rest, env_lookup, out),
        "publish" => publish::run_publish(rest, out),
        other => Err(CliError::Usage(format!("unknown subcommand '{other}' (expected 'keygen', 'manifest', or 'publish')"))),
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
    let mut bundle_specs: Vec<FromBundleSpec> = Vec::new();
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
            "--from-bundle" => {
                let val = next_flag_value(args, &mut i, inline, flag)?;
                bundle_specs.push(parse_from_bundle_spec(val).map_err(CliError::Usage)?);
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
    if bundle_specs.is_empty() && version.is_none() {
        return Err(CliError::Usage("missing required --version option".to_owned()));
    }
    let sequence = require_opt(sequence, "--sequence")?;
    if target_specs.is_empty() && bundle_specs.is_empty() {
        return Err(CliError::Usage(
            "at least one --target <key>=<file>[@<url>] or --from-bundle <path> is required"
                .to_owned(),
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

    let (mut targets, bundle_version) =
        ingest_bundle_specs(&bundle_specs).map_err(|e| CliError::Runtime(e.to_string()))?;
    let mut target_index: HashMap<String, usize> = targets
        .iter()
        .enumerate()
        .map(|(idx, t)| (t.target_key.clone(), idx))
        .collect();
    if let (Some(explicit), Some(from_bundle)) = (version.as_deref(), bundle_version.as_deref())
        && explicit != from_bundle
    {
        return Err(CliError::Usage(format!(
            "conflicting --version '{explicit}' vs --from-bundle version '{from_bundle}'"
        )));
    }
    let version = require_opt(version.or(bundle_version), "--version")?;

    for spec in target_specs {
        if target_index.contains_key(&spec.target_key) {
            return Err(CliError::Usage(format!(
                "duplicate --target key '{}'",
                spec.target_key
            )));
        }
        let (size, checksum) = hash_artifact_file(&spec.file)?;
        target_index.insert(spec.target_key.clone(), targets.len());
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
    if manifest_json.len() > MAX_MANIFEST_BYTES {
        return Err(CliError::Runtime(format!(
            "generated manifest is {} bytes, exceeding the {} byte StaticJsonFeed limit",
            manifest_json.len(),
            MAX_MANIFEST_BYTES
        )));
    }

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

fn starts_with_url_scheme(s: &str) -> bool {
    let Some((scheme, _)) = s.split_once("://") else {
        return false;
    };
    let bytes = scheme.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'))
}

fn split_file_and_url(rhs: &str, flag_label: &str) -> Result<(PathBuf, String), CliError> {
    if rhs.is_empty() {
        return Err(CliError::Usage(format!(
            "{flag_label} requires a file path after '='"
        )));
    }
    let at_positions: Vec<usize> = rhs.match_indices('@').map(|(idx, _)| idx).collect();
    let (file_str, explicit_url) = if at_positions.is_empty() {
        (rhs, None)
    } else if let Some(&pos) = at_positions
        .iter()
        .rev()
        .find(|&&pos| starts_with_url_scheme(&rhs[pos + 1..]))
    {
        if pos == 0 {
            return Err(CliError::Usage(format!(
                "invalid {flag_label} file[@url] specification '{rhs}'"
            )));
        }
        (&rhs[..pos], Some(&rhs[pos + 1..]))
    } else if Path::new(rhs).is_file() {
        (rhs, None)
    } else if let Some(&pos) = at_positions
        .iter()
        .rev()
        .find(|&&pos| pos > 0 && Path::new(&rhs[..pos]).is_file())
    {
        let after = &rhs[pos + 1..];
        if after.is_empty() {
            return Err(CliError::Usage(format!(
                "invalid {flag_label} file[@url] specification '{rhs}'"
            )));
        }
        (&rhs[..pos], Some(after))
    } else {
        let pos = at_positions[0];
        let before = &rhs[..pos];
        let after = &rhs[pos + 1..];
        if before.is_empty() || after.is_empty() {
            return Err(CliError::Usage(format!(
                "invalid {flag_label} file[@url] specification '{rhs}'"
            )));
        }
        (before, Some(after))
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
    let next = args
        .get(*idx + 1)
        .map(String::as_str)
        .filter(|v| !v.starts_with("--"))
        .ok_or_else(|| {
            CliError::Usage(format!(
                "missing value for {flag} (use {flag}=<value> for values starting with '--')"
            ))
        })?;
    *idx += 1;
    Ok(next)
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
        let mut file = open_create_new_file(dest, true).map_err(|e| match e.kind() {
            io::ErrorKind::AlreadyExists => CliError::Runtime(format!(
                "refusing to overwrite existing seed file '{}' (pass --force to overwrite)",
                dest.display()
            )),
            _ => CliError::Runtime(format!("creating seed file '{}': {e}", dest.display())),
        })?;
        if let Err(e) = write_and_sync(&mut file, bytes) {
            drop(file);
            drop(std::fs::remove_file(dest));
            return Err(CliError::Runtime(format!("writing seed file '{}': {e}", dest.display())));
        }
        return Ok(());
    }
    write_atomic_file(dest, bytes, true, "seed file")
}

fn write_atomic_file(dest: &Path, bytes: &[u8], restricted: bool, label: &str) -> Result<(), CliError> {
    ensure_parent_dir(dest)?;
    let tmp = sibling_temp_path(dest);
    let mut file = open_create_new_file(&tmp, restricted)
        .map_err(|e| CliError::Runtime(format!("creating temporary {label} '{}': {e}", tmp.display())))?;
    if let Err(e) = write_and_sync(&mut file, bytes) {
        drop(file);
        drop(std::fs::remove_file(&tmp));
        return Err(CliError::Runtime(format!("writing temporary {label} '{}': {e}", tmp.display())));
    }
    drop(file);
    std::fs::rename(&tmp, dest).map_err(|e| {
        drop(std::fs::remove_file(&tmp));
        CliError::Runtime(format!("renaming temporary {label} '{}' to '{}': {e}", tmp.display(), dest.display()))
    })
}

#[path = "rune_update_sign_publish.rs"]
mod publish;
#[cfg(test)]
#[path = "rune_update_sign_tests.rs"]
mod tests;
