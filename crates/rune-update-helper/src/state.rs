//! Pure, explicit lifecycle state machine for `rune-update-helper`.
//!
//! Contains zero I/O and zero `unsafe` so every transition, token check, disconnect, expiry, and
//! orphaned post-swap recovery branch is deterministically unit-tested on every platform.

#![forbid(unsafe_code)]

use std::path::PathBuf;

use rune_update::privileged::{HelperError, HelperStateKind, TxToken};

/// Kernel file identity `(st_dev, st_ino)` used to match executables and directories without
/// trusting path strings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileId {
    pub dev: u64,
    pub ino: u64,
}

/// Explicit helper transaction state (at most one active transaction at a time).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Idle,
    Preparing {
        attempt: u64,
        owner_conn: u64,
        deadline_ns: u64,
    },
    Prepared {
        token: TxToken,
        owner_conn: u64,
        version: String,
        stage_dir: PathBuf,
        staged_app: PathBuf,
        new_exe_id: FileId,
        deadline_ns: u64,
    },
    Swapped {
        /// `None` once the originating supervisor disconnected or the helper restarted (only
        /// `commit_pending` from the matching `new_exe_id` can commit an orphaned swap).
        token: Option<TxToken>,
        owner_conn: Option<u64>,
        old_version: String,
        new_version: String,
        stage_dir: PathBuf,
        backup_dir: PathBuf,
        old_exe_id: FileId,
        new_exe_id: FileId,
        deadline_ns: u64,
    },
    RollingBack {
        stage_dir: PathBuf,
        backup_dir: PathBuf,
        old_exe_id: FileId,
        new_exe_id: FileId,
    },
}

impl State {
    pub const fn kind(&self) -> HelperStateKind {
        match self {
            Self::Idle => HelperStateKind::Idle,
            Self::Preparing { .. } => HelperStateKind::Preparing,
            Self::Prepared { .. } => HelperStateKind::Prepared,
            Self::Swapped { .. } => HelperStateKind::Swapped,
            Self::RollingBack { .. } => HelperStateKind::RollingBack,
        }
    }

    pub fn pending_version(&self) -> Option<&str> {
        match self {
            Self::Prepared { version, .. } => Some(version.as_str()),
            Self::Swapped { new_version, .. } => Some(new_version.as_str()),
            _ => None,
        }
    }
}

/// Inputs advancing [`State`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    BeginPrepare {
        attempt: u64,
        conn_id: u64,
        deadline_ns: u64,
    },
    PrepareSucceeded {
        attempt: u64,
        token: TxToken,
        version: String,
        stage_dir: PathBuf,
        staged_app: PathBuf,
        new_exe_id: FileId,
        deadline_ns: u64,
    },
    PrepareFailed {
        attempt: u64,
    },
    Cancel {
        token: TxToken,
        now_ns: u64,
    },
    SwapSucceeded {
        token: TxToken,
        old_version: String,
        backup_dir: PathBuf,
        old_exe_id: FileId,
        deadline_ns: u64,
    },
    SwapFailed {
        token: TxToken,
    },
    Commit {
        token: TxToken,
        now_ns: u64,
    },
    CommitPending {
        version: String,
        caller_exe_id: Option<FileId>,
        now_ns: u64,
    },
    Rollback {
        token: TxToken,
    },
    RollbackFinished,
    Disconnect {
        conn_id: u64,
        new_exe_running: bool,
    },
    Tick {
        now_ns: u64,
        new_exe_running: bool,
    },
}

/// Side effects emitted by [`step`] for the daemon service to execute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    RemoveDir(PathBuf),
    ClearJournal,
    ReleaseLock,
    PerformRollback {
        stage_dir: PathBuf,
        backup_dir: PathBuf,
        old_exe_id: FileId,
        new_exe_id: FileId,
    },
    ScheduleIdleExit,
}

/// Pure transition function for [`State`].
pub fn step(state: &mut State, event: Event) -> Result<Vec<Effect>, HelperError> {
    match event {
        Event::BeginPrepare {
            attempt,
            conn_id,
            deadline_ns,
        } => match state {
            State::Idle => {
                *state = State::Preparing {
                    attempt,
                    owner_conn: conn_id,
                    deadline_ns,
                };
                Ok(Vec::new())
            }
            State::Prepared {
                owner_conn,
                stage_dir,
                ..
            } if *owner_conn == conn_id => {
                let old_dir = stage_dir.clone();
                *state = State::Preparing {
                    attempt,
                    owner_conn: conn_id,
                    deadline_ns,
                };
                Ok(vec![Effect::RemoveDir(old_dir)])
            }
            State::Prepared { .. } | State::Preparing { .. } => Err(HelperError::busy(
                "another update transaction is already being prepared",
            )),
            State::Swapped { .. } | State::RollingBack { .. } => Err(HelperError::invalid_state(
                "cannot prepare while a swap is active",
            )),
        },

        Event::PrepareSucceeded {
            attempt,
            token,
            version,
            stage_dir,
            staged_app,
            new_exe_id,
            deadline_ns,
        } => match state {
            State::Preparing {
                attempt: cur,
                owner_conn,
                ..
            } if *cur == attempt => {
                let owner_conn = *owner_conn;
                *state = State::Prepared {
                    token,
                    owner_conn,
                    version,
                    stage_dir,
                    staged_app,
                    new_exe_id,
                    deadline_ns,
                };
                Ok(Vec::new())
            }
            _ => Ok(vec![Effect::RemoveDir(stage_dir)]),
        },

        Event::PrepareFailed { attempt } => match state {
            State::Preparing { attempt: cur, .. } if *cur == attempt => {
                *state = State::Idle;
                Ok(vec![Effect::ClearJournal])
            }
            _ => Ok(Vec::new()),
        },

        Event::Cancel { token, now_ns } => match state {
            State::Prepared {
                token: cur,
                stage_dir,
                deadline_ns,
                ..
            } => {
                if !cur.ct_eq(&token) {
                    return Err(HelperError::invalid_token("transaction token mismatch"));
                }
                if now_ns >= *deadline_ns {
                    return Err(HelperError::invalid_token("transaction token expired"));
                }
                let dir = stage_dir.clone();
                *state = State::Idle;
                Ok(vec![Effect::RemoveDir(dir), Effect::ClearJournal])
            }
            State::Swapped { .. } | State::RollingBack { .. } => Err(HelperError::invalid_state(
                "cannot cancel after swap; call rollback instead",
            )),
            _ => Err(HelperError::invalid_state("no prepared update to cancel")),
        },

        Event::SwapSucceeded {
            token,
            old_version,
            backup_dir,
            old_exe_id,
            deadline_ns,
        } => match state {
            State::Prepared {
                token: cur,
                owner_conn,
                version,
                stage_dir,
                new_exe_id,
                ..
            } if cur.ct_eq(&token) => {
                let next = State::Swapped {
                    token: Some(token),
                    owner_conn: Some(*owner_conn),
                    old_version,
                    new_version: version.clone(),
                    stage_dir: stage_dir.clone(),
                    backup_dir,
                    old_exe_id,
                    new_exe_id: *new_exe_id,
                    deadline_ns,
                };
                *state = next;
                Ok(Vec::new())
            }
            State::Prepared { .. } => Err(HelperError::invalid_token("transaction token mismatch")),
            _ => Err(HelperError::invalid_state("no prepared update to swap")),
        },

        Event::SwapFailed { token } => match state {
            State::Prepared {
                token: cur,
                stage_dir,
                ..
            } if cur.ct_eq(&token) => {
                let dir = stage_dir.clone();
                *state = State::Idle;
                Ok(vec![
                    Effect::RemoveDir(dir),
                    Effect::ClearJournal,
                    Effect::ReleaseLock,
                ])
            }
            _ => Ok(Vec::new()),
        },

        Event::Commit { token, now_ns } => match state {
            State::Swapped {
                token: Some(cur),
                stage_dir,
                deadline_ns,
                ..
            } => {
                if !cur.ct_eq(&token) {
                    return Err(HelperError::invalid_token("transaction token mismatch"));
                }
                if now_ns >= *deadline_ns {
                    return Err(HelperError::invalid_token("swap commit deadline expired"));
                }
                let dir = stage_dir.clone();
                *state = State::Idle;
                Ok(vec![
                    Effect::RemoveDir(dir),
                    Effect::ClearJournal,
                    Effect::ReleaseLock,
                    Effect::ScheduleIdleExit,
                ])
            }
            State::Swapped { token: None, .. } => Err(HelperError::invalid_token(
                "orphaned swap requires commit_pending from the new executable",
            )),
            _ => Err(HelperError::invalid_state("no active swap to commit")),
        },

        Event::CommitPending {
            version,
            caller_exe_id,
            now_ns,
        } => match state {
            State::Swapped {
                new_version,
                new_exe_id,
                stage_dir,
                deadline_ns,
                ..
            } => {
                if now_ns >= *deadline_ns {
                    return Err(HelperError::invalid_state(
                        "pending swap deadline expired",
                    ));
                }
                if version != *new_version {
                    return Err(HelperError::unauthorized(
                        "commit_pending version does not match pending swap",
                    ));
                }
                if caller_exe_id != Some(*new_exe_id) {
                    return Err(HelperError::unauthorized(
                        "commit_pending caller executable does not match swapped-in inode",
                    ));
                }
                let dir = stage_dir.clone();
                *state = State::Idle;
                Ok(vec![
                    Effect::RemoveDir(dir),
                    Effect::ClearJournal,
                    Effect::ReleaseLock,
                    Effect::ScheduleIdleExit,
                ])
            }
            _ => Err(HelperError::invalid_state("no pending swap to commit")),
        },

        Event::Rollback { token } => match state {
            State::Swapped {
                token: Some(cur),
                stage_dir,
                backup_dir,
                old_exe_id,
                new_exe_id,
                ..
            } => {
                if !cur.ct_eq(&token) {
                    return Err(HelperError::invalid_token("transaction token mismatch"));
                }
                let eff = Effect::PerformRollback {
                    stage_dir: stage_dir.clone(),
                    backup_dir: backup_dir.clone(),
                    old_exe_id: *old_exe_id,
                    new_exe_id: *new_exe_id,
                };
                *state = State::RollingBack {
                    stage_dir: stage_dir.clone(),
                    backup_dir: backup_dir.clone(),
                    old_exe_id: *old_exe_id,
                    new_exe_id: *new_exe_id,
                };
                Ok(vec![eff])
            }
            State::Swapped { token: None, .. } => {
                Err(HelperError::invalid_token("transaction token invalidated"))
            }
            _ => Err(HelperError::invalid_state("no active swap to roll back")),
        },

        Event::RollbackFinished => match state {
            State::RollingBack { stage_dir, .. } => {
                let dir = stage_dir.clone();
                *state = State::Idle;
                Ok(vec![
                    Effect::RemoveDir(dir),
                    Effect::ClearJournal,
                    Effect::ReleaseLock,
                ])
            }
            _ => Ok(Vec::new()),
        },

        Event::Disconnect {
            conn_id,
            new_exe_running,
        } => match state {
            State::Preparing { owner_conn, .. } if *owner_conn == conn_id => {
                *state = State::Idle;
                Ok(vec![Effect::ClearJournal])
            }
            State::Prepared {
                owner_conn,
                stage_dir,
                ..
            } if *owner_conn == conn_id => {
                let dir = stage_dir.clone();
                *state = State::Idle;
                Ok(vec![Effect::RemoveDir(dir), Effect::ClearJournal])
            }
            State::Swapped {
                token,
                owner_conn,
                stage_dir,
                backup_dir,
                old_exe_id,
                new_exe_id,
                ..
            } if *owner_conn == Some(conn_id) => {
                if new_exe_running {
                    *token = None;
                    *owner_conn = None;
                    Ok(Vec::new())
                } else {
                    let eff = Effect::PerformRollback {
                        stage_dir: stage_dir.clone(),
                        backup_dir: backup_dir.clone(),
                        old_exe_id: *old_exe_id,
                        new_exe_id: *new_exe_id,
                    };
                    *state = State::RollingBack {
                        stage_dir: stage_dir.clone(),
                        backup_dir: backup_dir.clone(),
                        old_exe_id: *old_exe_id,
                        new_exe_id: *new_exe_id,
                    };
                    Ok(vec![eff])
                }
            }
            _ => Ok(Vec::new()),
        },

        Event::Tick {
            now_ns,
            new_exe_running,
        } => match state {
            State::Preparing { deadline_ns, .. } if now_ns >= *deadline_ns => {
                *state = State::Idle;
                Ok(vec![Effect::ClearJournal])
            }
            State::Prepared {
                stage_dir,
                deadline_ns,
                ..
            } if now_ns >= *deadline_ns => {
                let dir = stage_dir.clone();
                *state = State::Idle;
                Ok(vec![Effect::RemoveDir(dir), Effect::ClearJournal])
            }
            State::Swapped {
                owner_conn,
                stage_dir,
                backup_dir,
                old_exe_id,
                new_exe_id,
                deadline_ns,
                ..
            } if now_ns >= *deadline_ns || (owner_conn.is_none() && !new_exe_running) => {
                let eff = Effect::PerformRollback {
                    stage_dir: stage_dir.clone(),
                    backup_dir: backup_dir.clone(),
                    old_exe_id: *old_exe_id,
                    new_exe_id: *new_exe_id,
                };
                *state = State::RollingBack {
                    stage_dir: stage_dir.clone(),
                    backup_dir: backup_dir.clone(),
                    old_exe_id: *old_exe_id,
                    new_exe_id: *new_exe_id,
                };
                Ok(vec![eff])
            }
            _ => Ok(Vec::new()),
        },
    }
}
