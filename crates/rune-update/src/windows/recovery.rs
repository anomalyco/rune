//! Windows supervisor post-publish recovery, `InPlace`-capable rollback, failed-stage retirement,
//! and post-apply finalization (Uninstall `DisplayVersion` refresh + `.old-*` sweep).

#![forbid(unsafe_code)]

use std::path::Path;
use std::time::Duration;

use crate::apply::WindowsApplyArgs;
use crate::crypto::DigestProvider;
#[cfg(test)]
use crate::crypto::ShaDigestProvider;
use crate::handoff::windows::{PublishFailure, post_publish_mismatch_outcome};
use crate::store::UpdateStore;

use super::receipt::ApplyLog;
use super::stamp::SwapId;
use super::supervisor::SupervisorConfig;
#[cfg(all(feature = "win-install", any(test, feature = "test-hooks")))]
use super::supervisor::TEST_UNINSTALL_KEY_ENV;
#[cfg(test)]
use super::bundle;
use super::{beside, plain, receipt, sweep};

pub(super) fn finalize_cleanup(
    args: &WindowsApplyArgs,
    cfg: &SupervisorConfig,
    old_dir: &Path,
    digest: &dyn DigestProvider,
    log: &ApplyLog,
) {
    // Refresh HKCU DisplayVersion strictly after readiness (or quit-only swap) succeeds so an
    // early-crash rollback never leaves the failed version registered in Windows Uninstall.
    refresh_uninstall_entry(args, cfg, log);
    match plain::retire_retrying(old_dir, Some(&args.exe)) {
        Ok(m) => log.line(&format!("retired previous bundle ({})", m.label())),
        Err(e) => log.line(&format!("previous bundle kept for later launch: {e}")),
    }
    let swept = sweep::sweep_post_apply_with_digest(
        &args.root,
        &args.staged,
        &args.version,
        &args.exe,
        cfg.companion_dll.as_deref(),
        cfg.store.as_deref(),
        digest,
    );
    if swept > 0 {
        log.line(&format!("swept {swept} superseded update bundle(s)"));
    }
    #[cfg(feature = "win-install")]
    {
        let removed =
            crate::win_install::adopt::cleanup_adopted_leftovers_after_update(&args.root);
        if !removed.is_empty() {
            log.line(&format!(
                "removed {} adopted installer leftover(s)",
                removed.len()
            ));
        }
    }
}

fn refresh_uninstall_entry(args: &WindowsApplyArgs, cfg: &SupervisorConfig, log: &ApplyLog) {
    if let Some(ref cb) = cfg.on_post_publish_refresh {
        match cb(&args.root) {
            Ok(true) => log.line("refreshed install metadata via host hook"),
            Ok(false) => log.line("host refresh hook reported no-op"),
            Err(e) => log.line(&format!("host refresh hook failed: {e}")),
        }
        return;
    }
    #[cfg(feature = "win-install")]
    {
        #[cfg(any(test, feature = "test-hooks"))]
        let env_base = std::env::var_os(TEST_UNINSTALL_KEY_ENV)
            .and_then(|v| v.into_string().ok())
            .filter(|s| !s.is_empty());
        #[cfg(not(any(test, feature = "test-hooks")))]
        let env_base: Option<String> = None;
        let isolated_base = cfg.registry_base.as_deref().or(env_base.as_deref());
        let base_key = isolated_base.unwrap_or(crate::win_install::UNINSTALL_KEY);
        let resolved = cfg
            .product
            .clone()
            .map(|mut p| {
                p.version = args.version.clone();
                p
            })
            .or_else(|| {
                crate::win_install::registry::find_product_by_root_under(
                    base_key,
                    &args.root,
                    &args.exe,
                    cfg.companion_dll.as_deref(),
                    &args.version,
                )
            });
        if let Some(updated) = resolved {
            let res = match isolated_base {
                Some(base) => crate::win_install::refresh_under(base, &updated, &args.root),
                None => crate::win_install::refresh(&updated, &args.root),
            };
            match res {
                Ok(true) => log.line("refreshed uninstall entry DisplayVersion"),
                Ok(false) => log.line("install root not registered; skipped uninstall refresh"),
                Err(e) => log.line(&format!("couldn't refresh uninstall entry: {e}")),
            }
        }
    }
    #[cfg(not(feature = "win-install"))]
    let _ = (args, cfg, log);
}

pub(super) fn retire_staged_if_safe(root: &Path, staged: &Path, exe_name: &str, log: &ApplyLog) {
    let Some(parent) = root.parent() else { return };
    if staged == root || staged.parent() != Some(parent) {
        return;
    }
    let Some(stage_name) = staged.file_name().map(|n| n.to_string_lossy()) else {
        return;
    };
    let root_name = super::dir_name(root);
    let ready_prefix = format!(".{root_name}.ready-");
    let staging_prefix = format!(".{root_name}.staging-");
    let safe = super::strip_prefix_ci(&stage_name, &ready_prefix).is_some()
        || super::strip_prefix_ci(&stage_name, &staging_prefix).is_some();
    if safe {
        match plain::retire_retrying(staged, Some(exe_name)) {
            Ok(_) => log.line(&format!("retired failed stage {}", staged.display())),
            Err(e) => log.line(&format!("kept failed stage {}: {e}", staged.display())),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PostPublishMismatchRecovery {
    pub(crate) reason: String,
    pub(crate) status: PublishFailure,
    pub(crate) kind: crate::store::ApplyFailureKind,
    pub(crate) relaunch_verified: bool,
}

#[cfg(test)]
pub(crate) fn recover_post_publish_mismatch(
    args: &WindowsApplyArgs,
    old_dir: &Path,
    companion_dll: Option<&str>,
    prior_id: Option<&bundle::BundleId>,
    store: Option<&dyn UpdateStore>,
    log: &ApplyLog,
) -> PostPublishMismatchRecovery {
    let prior = prior_id.cloned().map(SwapId::Full);
    recover_post_publish_mismatch_with(
        args,
        old_dir,
        companion_dll,
        prior.as_ref(),
        store,
        &ShaDigestProvider,
        log,
    )
}

pub(crate) fn recover_post_publish_mismatch_with(
    args: &WindowsApplyArgs,
    old_dir: &Path,
    companion_dll: Option<&str>,
    prior_id: Option<&SwapId>,
    store: Option<&dyn UpdateStore>,
    digest: &dyn DigestProvider,
    log: &ApplyLog,
) -> PostPublishMismatchRecovery {
    use crate::store::ApplyFailureKind;

    let base = "staged bundle could not be confirmed at install path";
    log.line(base);
    let mut upgraded_prior: Option<SwapId> = None;
    let (rollback_ok, detail) = if old_dir.join(&args.exe).is_file() {
        log.line(&format!(
            "rolling back {} after post-publish identity mismatch",
            args.version
        ));
        let mut on_inplace = || -> std::io::Result<()> {
            if let Some(id) = prior_id
                && let Some(full) =
                    id.upgrade_to_full(old_dir, &args.exe, companion_dll, digest)?
            {
                upgraded_prior = Some(full);
            }
            Ok(())
        };
        match rollback_published_inner(
            &args.root,
            old_dir,
            &args.staged,
            &args.exe,
            companion_dll,
            false,
            store,
            log,
            &mut on_inplace,
        ) {
            Ok(()) => (true, None),
            Err(err) => (false, Some(format!("rollback failed: {err}"))),
        }
    } else if old_dir.exists() {
        let m = format!(
            "previous backup at {} is missing {}",
            old_dir.display(),
            args.exe
        );
        (false, Some(m))
    } else {
        let m = format!("previous backup unavailable at {}", old_dir.display());
        (false, Some(m))
    };

    let effective_prior = upgraded_prior.as_ref().or(prior_id);
    let restored_ok = rollback_ok
        && effective_prior
            .is_some_and(|id| id.matches(&args.root, &args.exe, companion_dll, digest));
    let outcome = post_publish_mismatch_outcome(args.relaunch, rollback_ok, restored_ok);
    let detail = if rollback_ok && !restored_ok {
        Some("restored bundle failed prior identity verification".to_owned())
    } else {
        detail
    };
    let reason = match detail {
        Some(ref msg) => {
            log.line(msg);
            format!("{base}; {msg}")
        }
        None => {
            log.line("rollback restored verified previous install after identity mismatch");
            base.to_owned()
        }
    };
    let kind = if outcome.status == PublishFailure::Restored {
        ApplyFailureKind::VerificationFailed
    } else {
        ApplyFailureKind::RollbackFailed
    };
    if outcome.status == PublishFailure::Unrestored && args.relaunch {
        log.line("refusing to relaunch unverified install after rollback failure");
    }
    PostPublishMismatchRecovery {
        reason,
        status: outcome.status,
        kind,
        relaunch_verified: outcome.relaunch_verified,
    }
}

/// Restores `old_dir` back into `root` using `InPlace`-capable [`plain::publish_ext`], retires the
/// crashed replacement bundle (`discard`, leaving `.failed-<pid>` for the next `sweep` if mapped
/// by a hardlinked helper), and clears `.<root>.stage-receipt.json` + store staged receipt ONLY
/// when they reference `failed_stage`.
#[allow(clippy::too_many_arguments)]
pub(super) fn rollback_published(
    root: &Path,
    old_dir: &Path,
    failed_stage: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
    prefer_inplace: bool,
    store: Option<&dyn UpdateStore>,
    log: &ApplyLog,
) -> Result<(), String> {
    rollback_published_inner(
        root,
        old_dir,
        failed_stage,
        exe_name,
        companion_dll,
        prefer_inplace,
        store,
        log,
        &mut || Ok(()),
    )
}

#[allow(clippy::too_many_arguments)]
fn rollback_published_inner(
    root: &Path,
    old_dir: &Path,
    failed_stage: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
    prefer_inplace: bool,
    store: Option<&dyn UpdateStore>,
    log: &ApplyLog,
    on_inplace: &mut dyn FnMut() -> std::io::Result<()>,
) -> Result<(), String> {
    let discard = beside(root, &format!("failed-{}", std::process::id()));
    let mut try_txf = true;
    let mut inplace_prepared = false;
    for attempt in 0..32u32 {
        let allow_inplace = prefer_inplace || attempt >= 4;
        let res = if root.exists() {
            if allow_inplace && !inplace_prepared {
                inplace_prepared = true;
                if let Err(err) = on_inplace() {
                    return Err(format!(
                        "prior bundle verification failed before in-place rollback: {err}"
                    ));
                }
            }
            plain::publish_ext(
                root,
                old_dir,
                &discard,
                Some(exe_name),
                companion_dll,
                &mut try_txf,
                allow_inplace,
            )
            .map(|_| ())
            .map_err(|(e, s)| (e.io, s))
        } else {
            std::fs::rename(old_dir, root).map_err(|e| (e, PublishFailure::Unrestored))
        };
        match res {
            Ok(()) => {
                std::fs::remove_file(root.join(plain::EVACUATION_COMPLETE_MARKER)).ok();
                if discard.exists() {
                    match plain::retire_retrying(&discard, Some(exe_name)) {
                        Ok(_) => log.line("retired crashed replacement bundle"),
                        Err(e) => log.line(&format!(
                            "crashed bundle kept as {} for next sweep: {e}",
                            discard.display()
                        )),
                    }
                }
                if let Some(stage_name) = failed_stage.file_name().and_then(|n| n.to_str()) {
                    if let Some(store) = store {
                        receipt::clear_stage_if_dir(root, store, stage_name);
                    } else {
                        #[cfg(feature = "win-install")]
                        crate::win_install::clear_stage_receipt(root, Some(stage_name));
                    }
                }
                return Ok(());
            }
            Err((e, _)) if attempt + 1 < 32 => {
                if attempt.is_multiple_of(8) {
                    log.line(&format!("rollback retry {}: {e}", attempt + 1));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err((e, _)) => return Err(e.to_string()),
        }
    }
    Err("rollback retries exhausted".to_owned())
}