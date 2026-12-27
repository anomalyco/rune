//! Iterative walkers and `Drop` for nested [`AnyWindowSpec`] trees.

use super::AnyWindowSpec;

impl Drop for AnyWindowSpec {
    fn drop(&mut self) {
        let Some(mut root) = self.0.take() else { return };
        let mut stack = root.take_windows();
        drop(root);
        while let Some(mut spec) = stack.pop() {
            if let Some(mut inner) = spec.0.take() {
                let children = inner.take_windows();
                if !children.is_empty() {
                    stack.extend(children);
                }
                drop(inner);
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
#[inline(never)]
pub(super) fn collect_service_messages_iter(root: &AnyWindowSpec, out: &mut Vec<String>) {
    root.inner().collect_own_service_messages(out);
    let children = root.inner().child_windows();
    if children.is_empty() {
        return;
    }
    let mut stack: Vec<&AnyWindowSpec> = children.iter().rev().collect();
    while let Some(win) = stack.pop() {
        win.inner().collect_own_service_messages(out);
        stack.extend(win.inner().child_windows().iter().rev());
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
#[inline(never)]
pub(super) fn opens_at_launch_iter(root: &AnyWindowSpec) -> bool {
    if root.inner().opens_at_launch_self() {
        return true;
    }
    let children = root.inner().child_windows();
    if children.is_empty() {
        return false;
    }
    let mut stack: Vec<&AnyWindowSpec> = children.iter().rev().collect();
    while let Some(win) = stack.pop() {
        if win.inner().opens_at_launch_self() {
            return true;
        }
        stack.extend(win.inner().child_windows().iter().rev());
    }
    false
}

/// Each window followed by those its app added with `App::window`, depth first.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn flatten(windows: impl IntoIterator<Item = AnyWindowSpec>) -> Vec<AnyWindowSpec> {
    flatten_iter(&mut windows.into_iter())
}

#[inline(never)]
fn flatten_iter(windows: &mut dyn Iterator<Item = AnyWindowSpec>) -> Vec<AnyWindowSpec> {
    let mut out = Vec::new();
    let mut stack = Vec::new();
    for window in windows {
        stack.push(window);
        while let Some(mut current) = stack.pop() {
            let children = current.inner_mut().take_windows();
            out.push(current);
            stack.extend(children.into_iter().rev());
        }
    }
    out
}

/// Like [`flatten`], then appends every window's registered and queued overlays after all windows
/// (for headless `--list-windows`, `--window`, scripting, and `--desktop`).
#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "json"))), allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn flatten_with_overlays(windows: impl IntoIterator<Item = AnyWindowSpec>) -> Vec<AnyWindowSpec> {
    flatten_with_overlays_iter(&mut windows.into_iter())
}

#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "json"))), allow(dead_code))]
#[inline(never)]
fn flatten_with_overlays_iter(windows: &mut dyn Iterator<Item = AnyWindowSpec>) -> Vec<AnyWindowSpec> {
    let mut out = flatten_iter(windows);
    let mut overlays = Vec::new();
    for window in &mut out {
        overlays.extend(window.inner_mut().take_overlays());
    }
    out.extend(overlays);
    out
}
