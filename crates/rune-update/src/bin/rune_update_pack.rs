//! Command-line tool for packing an already-built (signed/notarized) app directory into a
//! deterministic `.tar.zst` update payload, generating `rnpatch-v1` (or `ocpatch-v1`) delta
//! patches from one or more previous `.tar.zst` payloads, and emitting a `schema: 1`
//! `.bundle.json` receipt ready for `rune-update-sign manifest --from-bundle`.
//!
//! Build with `--features packaging,fast-diff` in release CI to enable multithreaded `libzstd`
//! (`zstdmt`) compression for full `.tar.zst` payloads and parallel `bidiff` + `zstdmt` delta
//! patch generation.

#![forbid(unsafe_code)]

use std::fmt::{self, Write as _};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_update::delta::{DiffOptions, create_patch};
use rune_update::model::PatchFormat;
use rune_update::packaging::manifest::sha256_reader;
use rune_update::tar_zst::{PackOptions, Policy, pack_dir_with_threads, unpack_file};

const HELP: &str = "\
Usage: rune-update-pack --app-dir <dir> --out <payload.tar.zst> --target <triple> [options]

Required options:
  --app-dir <dir>             Signed/notarized app directory to pack
  -o, --out <file.tar.zst>    Output full .tar.zst update payload path
  --target <triple>           Target triple or label (e.g. aarch64-apple-darwin)

Optional options:
  --from <prev.tar.zst>       Previous .tar.zst payload to diff against (repeatable)
  --patch-dir <dir>           Output directory for delta patches (default: --out's parent)
  --patch-format <fmt>        rnpatch-v1 (default) or ocpatch-v1
  --target-key <key>          Explicit manifest target key override (e.g. macos-arm64-zst)
  --root-prefix <name>        Single top-level directory prefix inside the .tar.zst
  --zstd-level <1..22>        Zstandard compression level (default: 19 for pack)
  --threads <n>               Worker thread cap for packing and delta generation (default: auto)
  --no-symlinks               Reject symbolic links when packing
  --version <ver>             Release version recorded in the receipt
  --build-version <ver>       Build version recorded in the receipt
  --app-id <id>               Application identifier recorded in the receipt
  --name <name>               Display name recorded in the receipt
  --executable <bin>          Executable name recorded in the receipt
  --signed                    Mark receipt as signed
  --notarized                 Mark receipt as notarized
  --receipt <file.json>       Write schema: 1 .bundle.json receipt (default: stdout)
  -h, --help                  Print this help message
";

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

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

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Result<Self, CliError> {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-update-pack-{tag}-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir)
            .map_err(|e| CliError::Runtime(format!("creating temp dir '{}': {e}", dir.display())))?;
        Ok(Self(dir))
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

struct PackArgs {
    app_dir: PathBuf,
    out: PathBuf,
    target: String,
    target_key: Option<String>,
    root_prefix: Option<String>,
    from_archives: Vec<PathBuf>,
    patch_dir: Option<PathBuf>,
    patch_format: PatchFormat,
    zstd_level: Option<i32>,
    threads: Option<u32>,
    symlinks: bool,
    version: String,
    build_version: String,
    app_id: String,
    name: String,
    executable: String,
    signed: bool,
    notarized: bool,
    receipt: Option<PathBuf>,
}

struct EmittedPatch {
    format: PatchFormat,
    path: String,
    bytes: u64,
    sha256: String,
    from_sha256: String,
    to_sha256: String,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut stdout = io::stdout().lock();
    match run_cli(&args, &mut stdout) {
        Ok(()) => ExitCode::SUCCESS,
        Err(CliError::Usage(msg)) => {
            drop(writeln!(io::stderr(), "error: {msg}\n"));
            drop(write!(io::stderr(), "{HELP}"));
            ExitCode::from(2)
        }
        Err(CliError::Runtime(msg)) => {
            drop(writeln!(io::stderr(), "error: {msg}"));
            ExitCode::FAILURE
        }
    }
}

fn next_val<'a>(args: &'a [String], i: &mut usize, flag: &str) -> Result<&'a str, CliError> {
    *i += 1;
    args.get(*i)
        .map(String::as_str)
        .ok_or_else(|| CliError::Usage(format!("{flag} requires a value")))
}

fn parse_args(args: &[String]) -> Result<Option<PackArgs>, CliError> {
    let mut app_dir = None;
    let mut out = None;
    let mut target = None;
    let mut target_key = None;
    let mut root_prefix = None;
    let mut from_archives = Vec::new();
    let mut patch_dir = None;
    let mut patch_format = PatchFormat::RunePatchV1;
    let mut zstd_level = None;
    let mut threads = None;
    let mut symlinks = true;
    let mut version = String::new();
    let mut build_version = String::new();
    let mut app_id = String::new();
    let mut name = String::new();
    let mut executable = String::new();
    let mut signed = false;
    let mut notarized = false;
    let mut receipt = None;

    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        match flag {
            "-h" | "--help" => return Ok(None),
            "--app-dir" => app_dir = Some(PathBuf::from(next_val(args, &mut i, flag)?)),
            "-o" | "--out" => out = Some(PathBuf::from(next_val(args, &mut i, flag)?)),
            "--target" => target = Some(next_val(args, &mut i, flag)?.to_owned()),
            "--target-key" => target_key = Some(next_val(args, &mut i, flag)?.to_owned()),
            "--root-prefix" => root_prefix = Some(next_val(args, &mut i, flag)?.to_owned()),
            "--from" => from_archives.push(PathBuf::from(next_val(args, &mut i, flag)?)),
            "--patch-dir" => patch_dir = Some(PathBuf::from(next_val(args, &mut i, flag)?)),
            "--patch-format" => {
                let raw = next_val(args, &mut i, flag)?;
                patch_format = match raw {
                    "rnpatch-v1" => PatchFormat::RunePatchV1,
                    "ocpatch-v1" => PatchFormat::OcPatchV1,
                    _ => {
                        return Err(CliError::Usage(format!(
                            "invalid --patch-format '{raw}'; expected rnpatch-v1 or ocpatch-v1"
                        )));
                    }
                };
            }
            "--zstd-level" => {
                let raw = next_val(args, &mut i, flag)?;
                let lvl: i32 = raw
                    .parse()
                    .map_err(|_| CliError::Usage(format!("invalid --zstd-level '{raw}'")))?;
                if !(1..=22).contains(&lvl) {
                    return Err(CliError::Usage("--zstd-level must be between 1 and 22".into()));
                }
                zstd_level = Some(lvl);
            }
            "--threads" => {
                let raw = next_val(args, &mut i, flag)?;
                let n: u32 = raw
                    .parse()
                    .map_err(|_| CliError::Usage(format!("invalid --threads '{raw}'")))?;
                threads = Some(n);
            }
            "--no-symlinks" => symlinks = false,
            "--version" => version = next_val(args, &mut i, flag)?.to_owned(),
            "--build-version" => build_version = next_val(args, &mut i, flag)?.to_owned(),
            "--app-id" => app_id = next_val(args, &mut i, flag)?.to_owned(),
            "--name" => name = next_val(args, &mut i, flag)?.to_owned(),
            "--executable" => executable = next_val(args, &mut i, flag)?.to_owned(),
            "--signed" => signed = true,
            "--notarized" => notarized = true,
            "--receipt" => receipt = Some(PathBuf::from(next_val(args, &mut i, flag)?)),
            other => return Err(CliError::Usage(format!("unknown option '{other}'"))),
        }
        i += 1;
    }

    let app_dir = app_dir.ok_or_else(|| CliError::Usage("--app-dir is required".into()))?;
    let out = out.ok_or_else(|| CliError::Usage("--out is required".into()))?;
    let target = target.ok_or_else(|| CliError::Usage("--target is required".into()))?;
    Ok(Some(PackArgs {
        app_dir,
        out,
        target,
        target_key,
        root_prefix,
        from_archives,
        patch_dir,
        patch_format,
        zstd_level,
        threads,
        symlinks,
        version,
        build_version,
        app_id,
        name,
        executable,
        signed,
        notarized,
        receipt,
    }))
}

fn hash_file(path: &Path) -> Result<(u64, String), CliError> {
    let mut f = File::open(path)
        .map_err(|e| CliError::Runtime(format!("opening '{}': {e}", path.display())))?;
    let (bytes, checksum) = sha256_reader(&mut f)
        .map_err(|e| CliError::Runtime(format!("hashing '{}': {e}", path.display())))?;
    Ok((bytes, checksum.to_hex()))
}

fn archive_stem(path: &Path) -> String {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("payload");
    let stripped = name
        .strip_suffix(".tar.zst")
        .or_else(|| name.strip_suffix(".tzst"))
        .unwrap_or(name);
    stripped.to_owned()
}

fn receipt_rel_path(receipt_dir: Option<&Path>, path: &Path) -> String {
    if let Some(dir) = receipt_dir
        && let Ok(rel) = path.strip_prefix(dir)
        && !rel.as_os_str().is_empty()
    {
        return rel.to_string_lossy().replace('\\', "/");
    }
    path.to_string_lossy().replace('\\', "/")
}

fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                write!(out, "\\u{:04x}", c as u32).ok();
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn render_receipt_json(
    cfg: &PackArgs,
    artifact_path: &str,
    artifact_bytes: u64,
    artifact_sha256: &str,
    patches: &[EmittedPatch],
) -> String {
    let mut s = String::new();
    s.push_str("{\n  \"schema\": 1,\n  \"app_id\": ");
    push_json_str(&mut s, &cfg.app_id);
    s.push_str(",\n  \"name\": ");
    push_json_str(&mut s, &cfg.name);
    s.push_str(",\n  \"executable\": ");
    push_json_str(&mut s, &cfg.executable);
    s.push_str(",\n  \"version\": ");
    push_json_str(&mut s, &cfg.version);
    s.push_str(",\n  \"build_version\": ");
    push_json_str(&mut s, &cfg.build_version);
    s.push_str(",\n  \"target\": ");
    push_json_str(&mut s, &cfg.target);
    write!(
        s,
        ",\n  \"signed\": {},\n  \"notarized\": {},\n  \"artifacts\": [\n    {{\n      \"format\": \"tar-zst\",\n      \"path\": ",
        cfg.signed, cfg.notarized
    )
    .ok();
    push_json_str(&mut s, artifact_path);
    write!(s, ",\n      \"bytes\": {artifact_bytes},\n      \"sha256\": ").ok();
    push_json_str(&mut s, artifact_sha256);
    if let Some(ref key) = cfg.target_key {
        s.push_str(",\n      \"target_key\": ");
        push_json_str(&mut s, key);
    }
    s.push_str(",\n      \"patches\": [");
    for (idx, p) in patches.iter().enumerate() {
        if idx > 0 {
            s.push(',');
        }
        s.push_str("\n        {\n          \"format\": ");
        push_json_str(&mut s, p.format.as_str());
        s.push_str(",\n          \"path\": ");
        push_json_str(&mut s, &p.path);
        write!(s, ",\n          \"bytes\": {},\n          \"sha256\": ", p.bytes).ok();
        push_json_str(&mut s, &p.sha256);
        s.push_str(",\n          \"from_sha256\": ");
        push_json_str(&mut s, &p.from_sha256);
        s.push_str(",\n          \"to_sha256\": ");
        push_json_str(&mut s, &p.to_sha256);
        s.push_str("\n        }");
    }
    if !patches.is_empty() {
        s.push_str("\n      ");
    }
    s.push_str("]\n    }\n  ]\n}\n");
    s
}

fn run_cli(args: &[String], out: &mut dyn Write) -> Result<(), CliError> {
    let Some(cfg) = parse_args(args)? else {
        out.write_all(HELP.as_bytes())
            .map_err(|e| CliError::Runtime(format!("writing help: {e}")))?;
        return Ok(());
    };

    let mut pack_opts = PackOptions {
        root_prefix: cfg.root_prefix.as_deref(),
        symlinks: cfg.symlinks,
        ..PackOptions::default()
    };
    if let Some(lvl) = cfg.zstd_level {
        pack_opts.zstd_level = lvl;
    }
    pack_dir_with_threads(&cfg.app_dir, &cfg.out, &pack_opts, cfg.threads).map_err(|e| {
        CliError::Runtime(format!(
            "packing '{}' -> '{}': {e}",
            cfg.app_dir.display(),
            cfg.out.display()
        ))
    })?;
    let (full_bytes, full_sha256) = hash_file(&cfg.out)?;

    let receipt_dir = cfg
        .receipt
        .as_deref()
        .and_then(Path::parent)
        .filter(|p| !p.as_os_str().is_empty());
    let patch_dir = cfg
        .patch_dir
        .clone()
        .or_else(|| {
            cfg.out
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf)
        })
        .unwrap_or_else(|| PathBuf::from("."));
    let stem = archive_stem(&cfg.out);
    let ext = match cfg.patch_format {
        PatchFormat::RunePatchV1 => "rnpatch",
        PatchFormat::OcPatchV1 => "ocpatch",
    };

    let mut patches = Vec::with_capacity(cfg.from_archives.len());
    for (idx, prev_archive) in cfg.from_archives.iter().enumerate() {
        let (_, from_sha256) = hash_file(prev_archive)?;
        let tmp = TempDir::new(&format!("base-{idx}"))?;
        let policy = Policy {
            symlinks: cfg!(unix) && cfg.symlinks,
            ..Policy::default()
        };
        unpack_file(prev_archive, tmp.path(), policy).map_err(|e| {
            CliError::Runtime(format!(
                "unpacking previous payload '{}': {e}",
                prev_archive.display()
            ))
        })?;
        let old_dir = match cfg.root_prefix.as_deref() {
            Some(prefix) if tmp.path().join(prefix).is_dir() => tmp.path().join(prefix),
            _ => tmp.path().to_path_buf(),
        };
        let short = &from_sha256[..from_sha256.len().min(12)];
        let patch_path = patch_dir.join(format!("{stem}-from-{short}.{ext}"));
        let mut diff_opts = DiffOptions {
            format: cfg.patch_format,
            zstd_threads: cfg.threads,
            from_sha256: Some(from_sha256.clone()),
            to_sha256: Some(full_sha256.clone()),
            ..DiffOptions::default()
        };
        if let Some(lvl) = cfg.zstd_level {
            diff_opts.zstd_level = lvl;
        }
        create_patch(&old_dir, &cfg.app_dir, &patch_path, &diff_opts).map_err(|e| {
            CliError::Runtime(format!(
                "creating delta patch from '{}': {e}",
                prev_archive.display()
            ))
        })?;
        let (patch_bytes, patch_sha256) = hash_file(&patch_path)?;
        patches.push(EmittedPatch {
            format: cfg.patch_format,
            path: receipt_rel_path(receipt_dir, &patch_path),
            bytes: patch_bytes,
            sha256: patch_sha256,
            from_sha256,
            to_sha256: full_sha256.clone(),
        });
    }

    let artifact_path = receipt_rel_path(receipt_dir, &cfg.out);
    let json = render_receipt_json(&cfg, &artifact_path, full_bytes, &full_sha256, &patches);
    if let Some(ref receipt_path) = cfg.receipt {
        if let Some(parent) = receipt_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).map_err(|e| {
                CliError::Runtime(format!("creating receipt dir '{}': {e}", parent.display()))
            })?;
        }
        fs::write(receipt_path, json.as_bytes()).map_err(|e| {
            CliError::Runtime(format!("writing receipt '{}': {e}", receipt_path.display()))
        })?;
    } else {
        out.write_all(json.as_bytes())
            .map_err(|e| CliError::Runtime(format!("writing receipt to stdout: {e}")))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune_update::packaging::bundle_receipt::load_bundle_receipt;

    #[test]
    fn packs_payload_and_delta_patch_into_ingestible_receipt() {
        let tmp = TempDir::new("e2e").expect("temp dir");
        let v1_dir = tmp.path().join("v1");
        let v2_dir = tmp.path().join("v2");
        fs::create_dir_all(&v1_dir).unwrap();
        fs::create_dir_all(&v2_dir).unwrap();
        fs::write(v1_dir.join("app.bin"), b"hello world v1 payload").unwrap();
        fs::write(v2_dir.join("app.bin"), b"hello world v2 payload").unwrap();

        let v1_zst = tmp.path().join("app-1.0.0.tar.zst");
        let v2_zst = tmp.path().join("app-2.0.0.tar.zst");
        let receipt = tmp.path().join("app.bundle.json");

        let mut sink = Vec::new();
        run_cli(
            &[
                "--app-dir".into(),
                v1_dir.to_string_lossy().into_owned(),
                "--out".into(),
                v1_zst.to_string_lossy().into_owned(),
                "--target".into(),
                "aarch64-apple-darwin".into(),
                "--zstd-level".into(),
                "3".into(),
                "--root-prefix".into(),
                "Demo.app".into(),
            ],
            &mut sink,
        )
        .expect("pack v1");

        sink.clear();
        run_cli(
            &[
                "--app-dir".into(),
                v2_dir.to_string_lossy().into_owned(),
                "--out".into(),
                v2_zst.to_string_lossy().into_owned(),
                "--target".into(),
                "aarch64-apple-darwin".into(),
                "--target-key".into(),
                "macos-arm64-zst".into(),
                "--version".into(),
                "2.0.0".into(),
                "--root-prefix".into(),
                "Demo.app".into(),
                "--zstd-level".into(),
                "3".into(),
                "--threads".into(),
                "2".into(),
                "--from".into(),
                v1_zst.to_string_lossy().into_owned(),
                "--receipt".into(),
                receipt.to_string_lossy().into_owned(),
            ],
            &mut sink,
        )
        .expect("pack v2 with delta");

        let (_, v1_sha) = hash_file(&v1_zst).unwrap();
        let (_, v2_sha) = hash_file(&v2_zst).unwrap();
        let ingested =
            load_bundle_receipt(&receipt, Some("https://releases.example.com/v2")).expect("ingest");
        assert_eq!(ingested.receipt.version, "2.0.0");
        assert_eq!(ingested.targets.len(), 1);
        let t = &ingested.targets[0];
        assert_eq!(t.target_key, "macos-arm64-zst");
        assert_eq!(t.checksum.to_hex(), v2_sha);
        assert_eq!(t.patches.len(), 1);
        assert_eq!(t.patches[0].format, PatchFormat::RunePatchV1);
        assert_eq!(t.patches[0].from_sha256, v1_sha);
        assert_eq!(t.patches[0].to_sha256.as_deref(), Some(v2_sha.as_str()));
        assert!(t.patches[0].url.starts_with("https://releases.example.com/v2/"));
    }
}
