//! Single-flight spawn claim and publish steps of [`SaveCoordinator`].

use std::thread::JoinHandle;

use super::state::{SavePhase, SpawningWorker};
use super::{BeginSpawn, FinishSpawnAction, SaveCoordinator};

impl SaveCoordinator {
    /// Claims the single in-flight save slot and marks a thread spawn in progress. Any previously
    /// finished worker handle is returned in [`BeginSpawn::Spawn::prev_worker`] for the caller to
    /// join outside the mutex BEFORE calling [`Self::finish_spawn`].
    pub fn try_begin_spawn_for(&self, release_ticket: Option<u64>) -> BeginSpawn {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let clean = s.dirty_gen == s.flushed_gen;
        let gen_id = s.dirty_gen;
        let effective_release =
            release_ticket.filter(|&t| Self::is_unpinned(&s) && t == s.activity_gen);
        match &mut s.phase {
            SavePhase::Shutdown { .. } => BeginSpawn::Skip,
            SavePhase::Spawning { release_when_idle: slot, worker } => {
                if let Some(ticket) = effective_release {
                    match *worker {
                        SpawningWorker::FinishedOk if clean => {
                            return BeginSpawn::AlreadyCleanRelease(ticket);
                        }
                        SpawningWorker::Running | SpawningWorker::FinishedOk => {
                            *slot = Some(ticket);
                        }
                        SpawningWorker::AbortedOrFailed => {}
                    }
                }
                BeginSpawn::Skip
            }
            SavePhase::Running { release_when_idle: slot, .. } => {
                if let Some(ticket) = effective_release {
                    *slot = Some(ticket);
                }
                BeginSpawn::Skip
            }
            SavePhase::Idle { last_worker } => {
                if clean {
                    return match effective_release {
                        Some(ticket) => BeginSpawn::AlreadyCleanRelease(ticket),
                        None => BeginSpawn::Skip,
                    };
                }
                let prev_worker = last_worker.take();
                s.phase = SavePhase::Spawning {
                    release_when_idle: effective_release,
                    worker: SpawningWorker::Running,
                };
                BeginSpawn::Spawn { gen_id, prev_worker }
            }
        }
    }

    /// Publishes the spawned save worker handle (or restores `Idle` on spawn failure) and signals
    /// any follow-up release/respawn if a fast worker already finished before `finish_spawn`.
    pub fn finish_spawn(&self, worker: Option<JoinHandle<()>>) -> FinishSpawnAction {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let clean = s.dirty_gen == s.flushed_gen;
        let unpinned = Self::is_unpinned(&s);
        let activity_gen = s.activity_gen;
        let action = match std::mem::replace(&mut s.phase, SavePhase::Idle { last_worker: None }) {
            SavePhase::Spawning { release_when_idle, worker: outcome } => match worker {
                Some(h) => match outcome {
                    SpawningWorker::Running => {
                        s.phase = SavePhase::Running { worker: Some(h), release_when_idle };
                        FinishSpawnAction::Done
                    }
                    SpawningWorker::FinishedOk => {
                        s.phase = SavePhase::Idle { last_worker: Some(h) };
                        let eligible =
                            release_when_idle.filter(|&t| unpinned && t == activity_gen);
                        if !clean {
                            FinishSpawnAction::Respawn { release_ticket: eligible }
                        } else if let Some(ticket) = eligible {
                            FinishSpawnAction::Release(ticket)
                        } else {
                            FinishSpawnAction::Done
                        }
                    }
                    SpawningWorker::AbortedOrFailed => {
                        s.phase = SavePhase::Idle { last_worker: Some(h) };
                        FinishSpawnAction::Done
                    }
                },
                None => {
                    s.phase = SavePhase::Idle { last_worker: None };
                    FinishSpawnAction::Done
                }
            },
            SavePhase::Shutdown { worker: existing, .. } => {
                s.phase = SavePhase::Shutdown { spawning: false, worker: worker.or(existing) };
                FinishSpawnAction::Done
            }
            other => {
                s.phase = other;
                FinishSpawnAction::Done
            }
        };
        drop(s);
        self.spawn_done.notify_all();
        action
    }
}
