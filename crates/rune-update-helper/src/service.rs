//! Stateful transaction coordinator driving [`crate::state::step`], durable [`crate::journal`]
//! writes, crash/disconnect recovery, `/tmp`-free parent-directory locking, and atomic
//! `renamex_np(RENAME_SWAP)` transitions.

use std::collections::HashSet;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rune_update::privileged::plist_read::read_plist_identity_with_key;
use rune_update::privileged::tx_files::{commit_files, renamex_swap, rollback_swap_strict};
use rune_update::privileged::{
    HelperError, HelperStatus, Reply, Request, TxToken,
};

use crate::HelperConfig;
use crate::journal::{self, Journal, JournalPhase};
use crate::paths::{
    DestParentLock, OwnerPolicy, ValidatedDest, ensure_private_dir, monotonic_now_ns,
    random_bytes_16, realtime_now_secs, resolve_bundle_exe, validate_dest_security,
    verify_inside_staging,
};
use crate::prepare::prepare_archive;
use crate::proc_scan::ProcessInspector;
use crate::state::{Effect, Event, FileId, State, step};
use crate::verify::BundleVerifier;

/// Authenticated peer metadata supplied by the XPC listener (public APIs only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallerInfo {
    pub conn_id: u64,
    pub euid: u32,
    pub pid: i32,
}

fn dur_ns(d: Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

/// Serial-queue coordinator for the privileged updater helper.
pub struct HelperService<V: BundleVerifier, P: ProcessInspector> {
    config: HelperConfig,
    allowed_teams: Vec<String>,
    bundle_requirement: String,
    peer_requirement: String,
    dest: ValidatedDest,
    installed_version: String,
    state_dir: PathBuf,
    staging_root: PathBuf,
    owner_policy: OwnerPolicy,
    verifier: V,
    procs: P,
    self_pid: i32,
    state: State,
    lock: Option<DestParentLock>,
    next_conn_id: u64,
    next_attempt: u64,
    active_conns: HashSet<u64>,
    idle_since_ns: u64,
}

impl<V: BundleVerifier, P: ProcessInspector> HelperService<V, P> {
    /// Validates `config`, ensures `0700` `state_dir` and same-volume `staging_root`, reads the
    /// installed bundle's identity via pure-Rust plist parsing, and executes startup journal
    /// recovery if a prior run crashed mid-transaction.
    pub fn new(
        config: HelperConfig,
        dest: ValidatedDest,
        state_dir: PathBuf,
        owner_policy: OwnerPolicy,
        verifier: V,
        procs: P,
    ) -> Result<Self, HelperError> {
        let (allowed_teams, bundle_requirement, peer_requirement) = config.validate_and_resolve()?;
        let uid = owner_policy.expected_uid();
        let _ = ensure_private_dir(&state_dir, uid, None)?;
        let staging_root = dest
            .parent
            .join(format!(".{}.staging", config.helper_identifier));
        let _ = ensure_private_dir(&staging_root, uid, Some(dest.parent_id.dev))?;

        let (installed_id, installed_version) =
            read_plist_identity_with_key(&dest.app, &config.version_key)
                .map_err(HelperError::verification)?;
        if installed_id != config.bundle_id {
            return Err(HelperError::unauthorized(format!(
                "installed bundle ID {installed_id:?} did not match configured {:?}",
                config.bundle_id
            )));
        }

        let now = monotonic_now_ns();
        let mut svc = Self {
            config,
            allowed_teams,
            bundle_requirement,
            peer_requirement,
            dest,
            installed_version,
            state_dir,
            staging_root,
            owner_policy,
            verifier,
            procs,
            self_pid: std::process::id() as i32,
            state: State::Idle,
            lock: None,
            next_conn_id: 1,
            next_attempt: 1,
            active_conns: HashSet::new(),
            idle_since_ns: now,
        };
        svc.recover_from_journal(now)?;
        Ok(svc)
    }

    pub fn peer_requirement(&self) -> &str {
        &self.peer_requirement
    }

    pub fn staging_root(&self) -> &Path {
        &self.staging_root
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    fn recover_from_journal(&mut self, now_ns: u64) -> Result<(), HelperError> {
        let Some(j) = journal::read_optional(&self.state_dir)? else {
            return Ok(());
        };
        if j.dest != self.dest.app {
            return Err(HelperError::verification(
                "journal dest does not match helper's containing .app bundle",
            ));
        }
        let (_, cur_exe_id) = resolve_bundle_exe(&self.dest.app)?;
        match j.phase {
            JournalPhase::Swapping => {
                if cur_exe_id == j.old_exe_id {
                    self.remove_staged_dir_safe(&j.stage_dir);
                    journal::clear(&self.state_dir)?;
                } else if cur_exe_id == j.new_exe_id {
                    self.recover_swapped(j, now_ns)?;
                } else {
                    return Err(HelperError::verification(
                        "journal Swapping recovery: installed executable matches neither old nor new inode",
                    ));
                }
            }
            JournalPhase::Swapped => {
                if cur_exe_id == j.old_exe_id {
                    self.remove_staged_dir_safe(&j.stage_dir);
                    journal::clear(&self.state_dir)?;
                } else {
                    self.recover_swapped(j, now_ns)?;
                }
            }
            JournalPhase::Committing => {
                self.remove_staged_dir_safe(&j.stage_dir);
                journal::clear(&self.state_dir)?;
                self.refresh_installed_identity()?;
            }
            JournalPhase::RollingBack => {
                if cur_exe_id == j.old_exe_id {
                    self.remove_staged_dir_safe(&j.stage_dir);
                    journal::clear(&self.state_dir)?;
                } else {
                    self.perform_verified_rollback(&j.stage_dir, &j.backup_dir, j.old_exe_id)?;
                    journal::clear(&self.state_dir)?;
                    self.refresh_installed_identity()?;
                }
            }
        }
        Ok(())
    }

    fn recover_swapped(&mut self, j: Journal, now_ns: u64) -> Result<(), HelperError> {
        if self.procs.is_exe_id_running(j.new_exe_id, self.self_pid) {
            self.state = State::Swapped {
                token: None,
                owner_conn: None,
                old_version: j.old_version,
                new_version: j.new_version,
                stage_dir: j.stage_dir,
                backup_dir: j.backup_dir,
                old_exe_id: j.old_exe_id,
                new_exe_id: j.new_exe_id,
                deadline_ns: now_ns.saturating_add(dur_ns(self.config.timeouts.swap_commit_timeout)),
            };
            Ok(())
        } else {
            let mut rb = j.clone();
            rb.phase = JournalPhase::RollingBack;
            journal::write_atomic(&self.state_dir, &rb)?;
            self.perform_verified_rollback(&j.stage_dir, &j.backup_dir, j.old_exe_id)?;
            journal::clear(&self.state_dir)?;
            self.refresh_installed_identity()?;
            Ok(())
        }
    }

    fn refresh_installed_identity(&mut self) -> Result<(), HelperError> {
        let (exe_rel, exe_id) = resolve_bundle_exe(&self.dest.app)?;
        let (_id, version) = read_plist_identity_with_key(&self.dest.app, &self.config.version_key)
            .map_err(HelperError::verification)?;
        self.dest.exe_rel = exe_rel;
        self.dest.exe_id = exe_id;
        self.installed_version = version;
        Ok(())
    }

    fn remove_staged_dir_safe(&self, dir: &Path) {
        if verify_inside_staging(
            &self.staging_root,
            dir,
            self.owner_policy.expected_uid(),
            self.dest.parent_id.dev,
        )
        .is_ok()
        {
            commit_files(dir).ok();
        }
    }

    fn perform_verified_rollback(
        &self,
        stage_dir: &Path,
        backup_dir: &Path,
        expected_old_exe: FileId,
    ) -> Result<(), HelperError> {
        let uid = self.owner_policy.expected_uid();
        let dev = self.dest.parent_id.dev;
        verify_inside_staging(&self.staging_root, stage_dir, uid, dev)?;
        verify_inside_staging(&self.staging_root, backup_dir, uid, dev)?;
        let (_rel, backup_exe_id) = resolve_bundle_exe(backup_dir)?;
        if backup_exe_id != expected_old_exe {
            return Err(HelperError::verification(
                "rollback backup executable inode does not match recorded old_exe_id",
            ));
        }
        let rechecked = validate_dest_security(&self.dest.app, self.owner_policy)?;
        if rechecked.parent_id != self.dest.parent_id {
            return Err(HelperError::verification(
                "destination parent inode changed before rollback",
            ));
        }
        rollback_swap_strict(&self.dest.app, backup_dir)
            .map_err(|e| HelperError::io(e.to_string()))?;
        self.remove_staged_dir_safe(stage_dir);
        Ok(())
    }

    fn apply_effects(&mut self, effects: Vec<Effect>) -> Result<(), HelperError> {
        for eff in effects {
            match eff {
                Effect::RemoveDir(dir) => self.remove_staged_dir_safe(&dir),
                Effect::ClearJournal => journal::clear(&self.state_dir)?,
                Effect::ReleaseLock => {
                    self.lock = None;
                }
                Effect::ScheduleIdleExit => {
                    self.idle_since_ns = monotonic_now_ns();
                }
                Effect::PerformRollback {
                    stage_dir,
                    backup_dir,
                    old_exe_id,
                    new_exe_id,
                } => {
                    let j = Journal {
                        phase: JournalPhase::RollingBack,
                        dest: self.dest.app.clone(),
                        old_version: self.installed_version.clone(),
                        new_version: self.installed_version.clone(),
                        stage_dir: stage_dir.clone(),
                        backup_dir: backup_dir.clone(),
                        old_exe_id,
                        new_exe_id,
                        created_at: realtime_now_secs(),
                    };
                    journal::write_atomic(&self.state_dir, &j)?;
                    self.perform_verified_rollback(&stage_dir, &backup_dir, old_exe_id)?;
                    let tail = step(&mut self.state, Event::RollbackFinished)?;
                    self.refresh_installed_identity().ok();
                    for t in tail {
                        match t {
                            Effect::RemoveDir(d) => self.remove_staged_dir_safe(&d),
                            Effect::ClearJournal => journal::clear(&self.state_dir)?,
                            Effect::ReleaseLock => self.lock = None,
                            Effect::ScheduleIdleExit => self.idle_since_ns = monotonic_now_ns(),
                            Effect::PerformRollback { .. } => {}
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn new_exe_running(&self) -> bool {
        match &self.state {
            State::Swapped { new_exe_id, .. } => {
                self.procs.is_exe_id_running(*new_exe_id, self.self_pid)
            }
            _ => false,
        }
    }

    /// Registers a new XPC connection, returning `None` if at `max_connections`.
    pub fn on_connect(&mut self) -> Option<u64> {
        if self.active_conns.len() >= self.config.limits.max_connections {
            return None;
        }
        let id = self.next_conn_id;
        self.next_conn_id = self.next_conn_id.saturating_add(1);
        self.active_conns.insert(id);
        Some(id)
    }

    /// Handles a disconnected XPC peer.
    pub fn on_disconnect(&mut self, conn_id: u64) {
        self.active_conns.remove(&conn_id);
        let running = self.new_exe_running();
        if let Ok(effects) = step(
            &mut self.state,
            Event::Disconnect {
                conn_id,
                new_exe_running: running,
            },
        ) {
            self.apply_effects(effects).ok();
        }
        if matches!(self.state, State::Idle) && self.active_conns.is_empty() {
            self.idle_since_ns = monotonic_now_ns();
        }
    }

    /// Runs deadline/orphan checks and returns `true` when the daemon may idle-exit.
    pub fn on_tick(&mut self) -> bool {
        self.on_tick_at(monotonic_now_ns())
    }

    /// Deterministic variant of [`Self::on_tick`] accepting an explicit monotonic timestamp.
    pub fn on_tick_at(&mut self, now_ns: u64) -> bool {
        let running = self.new_exe_running();
        if let Ok(effects) = step(
            &mut self.state,
            Event::Tick {
                now_ns,
                new_exe_running: running,
            },
        ) {
            self.apply_effects(effects).ok();
        }
        matches!(self.state, State::Idle)
            && self.active_conns.is_empty()
            && now_ns.saturating_sub(self.idle_since_ns)
                >= dur_ns(self.config.timeouts.idle_exit_timeout)
    }

    /// Dispatches a single validated [`Request`] from `caller`.
    pub fn handle_request(
        &mut self,
        caller: CallerInfo,
        req: Request,
        archive_fd: Option<OwnedFd>,
    ) -> Reply {
        let now = monotonic_now_ns();
        self.idle_since_ns = now;
        // Expire stale transactions before evaluating the new request so expired stage dirs are
        // always cleaned up.
        let running = self.new_exe_running();
        if let Ok(effects) = step(
            &mut self.state,
            Event::Tick {
                now_ns: now,
                new_exe_running: running,
            },
        ) {
            self.apply_effects(effects).ok();
        }
        match self.dispatch(caller, req, archive_fd, now) {
            Ok(reply) => reply,
            Err(err) => Reply::Error(err),
        }
    }

    fn dispatch(
        &mut self,
        caller: CallerInfo,
        req: Request,
        archive_fd: Option<OwnedFd>,
        now_ns: u64,
    ) -> Result<Reply, HelperError> {
        req.validate()?;
        match req {
            Request::Status => Ok(Reply::Status(HelperStatus {
                state: self.state.kind(),
                installed_version: self.installed_version.clone(),
                pending_version: self.state.pending_version().map(str::to_owned),
                helper_version: self.config.helper_version.clone(),
            })),

            Request::Prepare { version, ed25519 } => {
                let fd = archive_fd.ok_or_else(|| {
                    HelperError::invalid_request("prepare requires archive_fd")
                })?;
                let attempt = self.next_attempt;
                self.next_attempt = self.next_attempt.saturating_add(1);
                let prep_deadline =
                    now_ns.saturating_add(dur_ns(self.config.timeouts.prepare_timeout));
                let pre_effects = step(
                    &mut self.state,
                    Event::BeginPrepare {
                        attempt,
                        conn_id: caller.conn_id,
                        deadline_ns: prep_deadline,
                    },
                )?;
                self.apply_effects(pre_effects)?;

                let prepared = prepare_archive(
                    &self.config,
                    &self.allowed_teams,
                    &self.bundle_requirement,
                    &self.dest,
                    &self.staging_root,
                    self.owner_policy,
                    &self.installed_version,
                    fd,
                    &version,
                    ed25519.as_ref(),
                    prep_deadline,
                    &self.verifier,
                );
                match prepared {
                    Ok(bundle) => {
                        let token = TxToken::from_bytes(random_bytes_16()?);
                        let ttl_deadline = monotonic_now_ns()
                            .saturating_add(dur_ns(self.config.timeouts.prepared_ttl));
                        let effs = step(
                            &mut self.state,
                            Event::PrepareSucceeded {
                                attempt,
                                token,
                                version: bundle.version,
                                stage_dir: bundle.stage_dir,
                                staged_app: bundle.staged_app,
                                new_exe_id: bundle.new_exe_id,
                                deadline_ns: ttl_deadline,
                            },
                        )?;
                        self.apply_effects(effs)?;
                        Ok(Reply::Prepared { token })
                    }
                    Err(err) => {
                        if let Ok(effs) = step(&mut self.state, Event::PrepareFailed { attempt }) {
                            self.apply_effects(effs).ok();
                        }
                        Err(err)
                    }
                }
            }

            Request::Cancel { token } => {
                let effs = step(&mut self.state, Event::Cancel { token, now_ns })?;
                self.apply_effects(effs)?;
                Ok(Reply::Ok)
            }

            Request::Swap { token } => self.handle_swap(caller, token, now_ns),

            Request::Commit { token } => {
                if let State::Swapped {
                    token: Some(cur),
                    old_version,
                    new_version,
                    stage_dir,
                    backup_dir,
                    old_exe_id,
                    new_exe_id,
                    deadline_ns,
                    ..
                } = &self.state
                    && cur.ct_eq(&token)
                    && now_ns < *deadline_ns
                {
                    journal::write_atomic(
                        &self.state_dir,
                        &Journal {
                            phase: JournalPhase::Committing,
                            dest: self.dest.app.clone(),
                            old_version: old_version.clone(),
                            new_version: new_version.clone(),
                            stage_dir: stage_dir.clone(),
                            backup_dir: backup_dir.clone(),
                            old_exe_id: *old_exe_id,
                            new_exe_id: *new_exe_id,
                            created_at: realtime_now_secs(),
                        },
                    )?;
                }
                let effs = step(&mut self.state, Event::Commit { token, now_ns })?;
                self.apply_effects(effs)?;
                self.refresh_installed_identity()?;
                Ok(Reply::Ok)
            }

            Request::Rollback { token } => {
                let effs = step(&mut self.state, Event::Rollback { token })?;
                self.apply_effects(effs)?;
                Ok(Reply::Ok)
            }

            Request::CommitPending { version } => {
                let caller_exe_id = self.procs.pid_exe_id(caller.pid);
                if let State::Swapped {
                    old_version,
                    new_version,
                    stage_dir,
                    backup_dir,
                    old_exe_id,
                    new_exe_id,
                    deadline_ns,
                    ..
                } = &self.state
                    && now_ns < *deadline_ns
                    && version == *new_version
                    && caller_exe_id == Some(*new_exe_id)
                {
                    journal::write_atomic(
                        &self.state_dir,
                        &Journal {
                            phase: JournalPhase::Committing,
                            dest: self.dest.app.clone(),
                            old_version: old_version.clone(),
                            new_version: new_version.clone(),
                            stage_dir: stage_dir.clone(),
                            backup_dir: backup_dir.clone(),
                            old_exe_id: *old_exe_id,
                            new_exe_id: *new_exe_id,
                            created_at: realtime_now_secs(),
                        },
                    )?;
                }
                let effs = step(
                    &mut self.state,
                    Event::CommitPending {
                        version,
                        caller_exe_id,
                        now_ns,
                    },
                )?;
                self.apply_effects(effs)?;
                self.refresh_installed_identity()?;
                Ok(Reply::Ok)
            }
        }
    }

    fn handle_swap(
        &mut self,
        caller: CallerInfo,
        token: TxToken,
        now_ns: u64,
    ) -> Result<Reply, HelperError> {
        let (new_version, stage_dir, staged_app, new_exe_id) = match &self.state {
            State::Prepared {
                token: cur,
                version,
                stage_dir,
                staged_app,
                new_exe_id,
                deadline_ns,
                ..
            } => {
                if !cur.ct_eq(&token) {
                    return Err(HelperError::invalid_token("transaction token mismatch"));
                }
                if now_ns >= *deadline_ns {
                    return Err(HelperError::invalid_token("transaction token expired"));
                }
                (
                    version.clone(),
                    stage_dir.clone(),
                    staged_app.clone(),
                    *new_exe_id,
                )
            }
            _ => return Err(HelperError::invalid_state("no prepared update to swap")),
        };

        // Multi-user Busy check: never swap while another UID is running inside `dest`.
        if self
            .procs
            .has_other_uid_in_bundle(&self.dest.app, caller.euid, self.self_pid)?
        {
            return Err(HelperError::busy(
                "another user currently has a running process inside the app bundle",
            ));
        }

        // Re-verify destination parent/bundle ownership, no symlinks, and pinned inodes.
        let rechecked = validate_dest_security(&self.dest.app, self.owner_policy)?;
        if rechecked.parent_id != self.dest.parent_id || rechecked.exe_id != self.dest.exe_id {
            return Err(HelperError::verification(
                "destination bundle or parent directory changed since helper startup",
            ));
        }
        verify_inside_staging(
            &self.staging_root,
            &staged_app,
            self.owner_policy.expected_uid(),
            self.dest.parent_id.dev,
        )?;
        let (_, staged_exe_now) = resolve_bundle_exe(&staged_app)?;
        if staged_exe_now != new_exe_id {
            return Err(HelperError::verification(
                "staged executable inode changed before swap",
            ));
        }

        // Acquire non-blocking LOCK_EX directly on dest.parent() (no /tmp lock file).
        let lock = DestParentLock::acquire(&self.dest.parent, self.dest.parent_id, self.owner_policy)?;
        let old_exe_id = self.dest.exe_id;
        let old_version = self.installed_version.clone();
        // `renamex_np(RENAME_SWAP)` places the displaced bundle directly at `staged_app` inside
        // the root-owned `0700` `stage_dir`.
        let backup_dir = staged_app.clone();
        let mut j = Journal {
            phase: JournalPhase::Swapping,
            dest: self.dest.app.clone(),
            old_version: old_version.clone(),
            new_version,
            stage_dir,
            backup_dir: backup_dir.clone(),
            old_exe_id,
            new_exe_id,
            created_at: realtime_now_secs(),
        };
        journal::write_atomic(&self.state_dir, &j)?;

        if let Err(err) = renamex_swap(&staged_app, &self.dest.app) {
            drop(lock);
            if let Ok(effs) = step(&mut self.state, Event::SwapFailed { token }) {
                self.apply_effects(effs).ok();
            }
            return Err(HelperError::io(format!("renamex_np(RENAME_SWAP) failed: {err}")));
        }

        j.phase = JournalPhase::Swapped;
        if let Err(err) = journal::write_atomic(&self.state_dir, &j) {
            // Best-effort immediate restore if we cannot persist the Swapped journal.
            rollback_swap_strict(&self.dest.app, &backup_dir).ok();
            drop(lock);
            if let Ok(effs) = step(&mut self.state, Event::SwapFailed { token }) {
                self.apply_effects(effs).ok();
            }
            return Err(err);
        }

        self.lock = Some(lock);
        let deadline_ns = monotonic_now_ns()
            .saturating_add(dur_ns(self.config.timeouts.swap_commit_timeout));
        let effs = step(
            &mut self.state,
            Event::SwapSucceeded {
                token,
                old_version,
                backup_dir,
                old_exe_id,
                deadline_ns,
            },
        )?;
        self.apply_effects(effs)?;
        Ok(Reply::Ok)
    }
}
