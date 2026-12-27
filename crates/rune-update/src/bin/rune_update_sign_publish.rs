//! `rune-update-sign publish` CLI subcommand.

use std::io::Write;
use std::path::PathBuf;

use rune_update::packaging::publish::{
    CommandUploader, PublishRequest, VerifyMode,
};

use super::{
    CliError, next_non_empty, reject_inline, require_opt, set_once, split_flag, write_out,
};

pub(super) const PUBLISH_HELP: &str = "\
Usage: rune-update-sign publish [options]

Uploads release artifacts (payloads, delta patches, and extra installers) first,
verifies their public size or SHA-256, and uploads the manifest last. Refuses
older versions/sequences and refuses to overwrite existing versioned files with
different contents. Credentials are never accepted as flags and must come from
the environment inherited by --upload-cmd.

Required options:
  --manifest <latest.json>    Path to the signed schema: 1 manifest to publish
  --manifest-url <url>        Public URL of the manifest (used for monotonicity
                              checks and resolving relative artifact URLs)
  --upload-cmd <program>      Upload hook executable invoked as:
                              <program> [upload-args...] <local-path> <remote-key>
                              <content-type> <cache-control>

Optional options:
  --upload-arg <arg>          Leading argument passed to --upload-cmd (repeatable)
  --manifest-key <key>        Remote key for the manifest (default: manifest file name)
  --artifacts-dir <dir>       Directory holding local files referenced by the manifest
  --file <key>=<path>         Map a remote key/asset to a local file, or include an
                              extra installer file before the manifest (repeatable)
  --verify <size|sha256>      Public check mode (default: size; also checks
                              x-amz-checksum-sha256 / x-checksum-sha256 when present)
  --dry-run                   Validate and probe without uploading anything
  -h, --help                  Print this help message
";

pub(super) fn run_publish(args: &[String], out: &mut dyn Write) -> Result<(), CliError> {
    let mut manifest_path: Option<PathBuf> = None;
    let mut manifest_url: Option<String> = None;
    let mut manifest_key: Option<String> = None;
    let mut artifacts_dir: Option<PathBuf> = None;
    let mut upload_cmd: Option<String> = None;
    let mut upload_args: Vec<String> = Vec::new();
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let mut verify: Option<VerifyMode> = None;
    let mut dry_run = false;

    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(&args[i]);
        match flag {
            "-h" | "--help" => {
                reject_inline(flag, inline)?;
                return write_out(out, PUBLISH_HELP);
            }
            "--manifest" => {
                let v = next_non_empty(args, &mut i, inline, flag)?;
                set_once(&mut manifest_path, PathBuf::from(v), flag)?;
            }
            "--manifest-url" => {
                let v = next_non_empty(args, &mut i, inline, flag)?;
                set_once(&mut manifest_url, v.to_owned(), flag)?;
            }
            "--manifest-key" => {
                let v = next_non_empty(args, &mut i, inline, flag)?;
                set_once(&mut manifest_key, v.to_owned(), flag)?;
            }
            "--artifacts-dir" => {
                let v = next_non_empty(args, &mut i, inline, flag)?;
                set_once(&mut artifacts_dir, PathBuf::from(v), flag)?;
            }
            "--upload-cmd" => {
                let v = next_non_empty(args, &mut i, inline, flag)?;
                set_once(&mut upload_cmd, v.to_owned(), flag)?;
            }
            "--upload-arg" => {
                let v = next_non_empty(args, &mut i, inline, flag)?;
                upload_args.push(v.to_owned());
            }
            "--file" => {
                let v = next_non_empty(args, &mut i, inline, flag)?;
                let Some((key, path)) = v.split_once('=') else {
                    return Err(CliError::Usage(format!(
                        "invalid --file '{v}': expected <key>=<path>"
                    )));
                };
                if key.trim().is_empty() || path.trim().is_empty() {
                    return Err(CliError::Usage(format!(
                        "invalid --file '{v}': key and path must not be empty"
                    )));
                }
                files.push((key.trim().to_owned(), PathBuf::from(path)));
            }
            "--verify" => {
                let v = next_non_empty(args, &mut i, inline, flag)?;
                let mode = match v {
                    "size" => VerifyMode::Size,
                    "sha256" => VerifyMode::Sha256,
                    other => {
                        return Err(CliError::Usage(format!(
                            "invalid --verify '{other}': expected 'size' or 'sha256'"
                        )));
                    }
                };
                set_once(&mut verify, mode, flag)?;
            }
            "--dry-run" => {
                reject_inline(flag, inline)?;
                dry_run = true;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument '{other}' for publish"
                )));
            }
        }
        i += 1;
    }

    let manifest_path = require_opt(manifest_path, "--manifest")?;
    let manifest_url = require_opt(manifest_url, "--manifest-url")?;
    let program = require_opt(upload_cmd, "--upload-cmd")?;
    let manifest_key = match manifest_key {
        Some(k) => k,
        None => manifest_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .ok_or_else(|| {
                CliError::Usage("could not derive --manifest-key from --manifest path".to_owned())
            })?,
    };

    let req = PublishRequest {
        manifest_path,
        manifest_url,
        manifest_key,
        artifacts_dir,
        files,
        verify: verify.unwrap_or_default(),
        dry_run,
    };
    let mut uploader = CommandUploader {
        program,
        args: upload_args,
    };

    #[cfg(feature = "net")]
    {
        let transport = rune_update::transport::UreqTransport::new();
        let report = rune_update::packaging::publish::publish_release(&req, &transport, &mut uploader)
            .map_err(|e| CliError::Runtime(e.to_string()))?;
        if report.already_published {
            return write_out(out, "already published (manifest matches live bytes)\n");
        }
        writeln!(
            out,
            "uploaded={} skipped={} manifest_uploaded={}",
            report.uploaded.len(),
            report.skipped_existing.len(),
            report.manifest_uploaded
        )
        .map_err(|e| CliError::Runtime(format!("writing stdout: {e}")))
    }
    #[cfg(not(feature = "net"))]
    {
        let _ = (&req, &mut uploader, out);
        Err(CliError::Runtime(
            "publish requires rune-update's `net` feature (enabled by default)".to_owned(),
        ))
    }
}