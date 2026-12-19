//! Platforms without a recorder yet: starting fails with a clear message. Fake microphones
//! still work everywhere.
use super::control::StopOutcome;
use super::{MicPermission, Options, RecorderError, Shared};
use std::path::Path;
use std::sync::Arc;

pub(super) const IS_SUPPORTED: bool = false;

pub(crate) enum Session {}

pub(super) fn permission() -> MicPermission {
    MicPermission::Restricted
}

pub(super) fn request_permission(callback: Box<dyn FnOnce(MicPermission) + Send>) {
    callback(MicPermission::Restricted)
}

pub(super) fn preflight() -> Result<(), RecorderError> {
    Err(RecorderError::Unsupported("recording isn't supported on this platform".into()))
}

pub(super) fn start(
    _: &Arc<Shared>,
    _: rune_core::machine::Attempt,
    _: Option<&Path>,
    _: &Options,
) -> Result<Session, RecorderError> {
    Err(RecorderError::Unsupported("recording isn't supported on this platform".into()))
}

pub(super) fn pause(session: &Session) {
    match *session {}
}

pub(super) fn resume(session: &Session) {
    match *session {}
}

pub(super) fn stop(_shared: &Arc<Shared>, _attempt: rune_core::machine::Attempt, session: Session) -> StopOutcome {
    match session {}
}

pub(super) fn finish(session: Session) {
    match session {}
}

pub(super) fn cancel(session: Session) {
    match session {}
}
