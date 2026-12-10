//! Public permission queries, `Activity.onRequestPermissionsResult` forwarding, and the pending
//! callback queue for the Android 13+ `POST_NOTIFICATIONS` prompt.

use std::sync::{Mutex, OnceLock};

use super::jni::with_env;
use super::permissions::{
    launch_runtime_permission_request, mark_permission_requested, probe_permission,
    probe_permission_with, query_notifications_enabled,
};
use super::{lock, promote_app_context, promote_live_activity, resolve_vm};
use crate::Permission;
use crate::android_format::{
    self, PENDING_PERMISSION_CBS_MAX, PermissionRequestAction, REQUEST_CODE_POST_NOTIFICATIONS,
};

type PermissionCallback = Box<dyn FnOnce(Permission) + Send + 'static>;

fn pending_permission_cbs() -> &'static Mutex<Vec<PermissionCallback>> {
    static CBS: OnceLock<Mutex<Vec<PermissionCallback>>> = OnceLock::new();
    CBS.get_or_init(|| Mutex::new(Vec::new()))
}

fn take_permission_cbs() -> Vec<PermissionCallback> {
    lock(pending_permission_cbs()).drain(..).collect()
}

/// Forwards `Activity.onRequestPermissionsResult` so pending [`crate::request_permission`]
/// callbacks complete with the user's answer. Returns `true` when `request_code` matched
/// [`REQUEST_CODE_POST_NOTIFICATIONS`].
pub fn on_request_permissions_result(
    request_code: i32,
    permissions: &[&str],
    grant_results: &[i32],
) -> bool {
    if request_code != REQUEST_CODE_POST_NOTIFICATIONS {
        return false;
    }
    let enabled = query_notifications_enabled().unwrap_or(true);
    let interrupted = android_format::is_interrupted_permission_result(permissions, grant_results);
    let status = if interrupted {
        probe_permission().map_or(Permission::Denied, android_format::resolve_permission)
    } else {
        mark_permission_requested();
        android_format::permission_from_request_result(
            request_code,
            permissions,
            grant_results,
            enabled,
        )
        .unwrap_or(Permission::Denied)
    };
    for cb in take_permission_cbs() {
        crate::caught("a notification permission callback", (), || cb(status));
    }
    true
}

pub(crate) fn permission(cb: impl FnOnce(Permission) + Send + 'static) {
    let status =
        probe_permission().map_or(Permission::Unavailable, android_format::resolve_permission);
    crate::caught("a notification permission callback", (), || cb(status));
}

pub(crate) fn request_permission(cb: impl FnOnce(Permission) + Send + 'static) {
    // SAFETY: `vm` is live for the process lifetime.
    let decision = resolve_vm().and_then(|vm| unsafe {
        with_env(vm, |env| {
            let ctx = promote_app_context(env)?;
            let act = promote_live_activity(env);
            let probe = probe_permission_with(env, &ctx, act.as_ref())?;
            let has_activity = act.is_some();
            Some(android_format::plan_permission_request(probe, has_activity))
        })
        .flatten()
    });
    let Some(action) = decision else {
        cb(Permission::Unavailable);
        return;
    };
    match action {
        PermissionRequestAction::ReturnImmediate(status) => {
            crate::caught("a notification permission callback", (), || cb(status));
        }
        PermissionRequestAction::PromptRuntimePermission => {
            let should_launch = {
                let mut guard = lock(pending_permission_cbs());
                let first = guard.is_empty();
                if guard.len() < PENDING_PERMISSION_CBS_MAX {
                    guard.push(Box::new(cb));
                } else {
                    drop(guard);
                    crate::caught("a notification permission callback", (), || {
                        cb(Permission::Denied);
                    });
                    return;
                }
                first
            };
            if should_launch && !launch_runtime_permission_request() {
                let callbacks = take_permission_cbs();
                let fallback = probe_permission()
                    .map_or(Permission::Unavailable, android_format::resolve_permission);
                for pending in callbacks {
                    crate::caught("a notification permission callback", (), || {
                        pending(fallback)
                    });
                }
            }
        }
    }
}
