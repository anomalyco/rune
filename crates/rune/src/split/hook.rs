//! Zero-cost dispatch hook for `#[rune::split]` boundaries.
//!
//! When no scoped hook is installed, [`dispatch`] checks a single relaxed/acquire atomic counter
//! and awaits the body closure directly with zero heap allocation or TLS lookup. Headless test
//! controllers can install a thread-scoped [`SplitHook`] to inject pending states or typed
//! [`SplitError`] failures and automatically restore the previous state via [`SplitHookGuard`].

use std::cell::RefCell;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::error::SplitError;

/// Future returned by a scoped split hook before executing a `#[rune::split]` body.
pub type SplitHookFuture = Pin<Box<dyn Future<Output = Result<(), SplitError>>>>;

/// Thread-scoped split interception callback installed by test controllers.
pub type SplitHook = Rc<dyn Fn(&'static str) -> SplitHookFuture>;

static ACTIVE_HOOKS: AtomicUsize = AtomicUsize::new(0);

rune_core::tls::thread_local! {
    static CURRENT_HOOK: RefCell<Option<SplitHook>> = const { RefCell::new(None) };
}

/// RAII guard that restores the previous thread-local split hook when dropped.
pub struct SplitHookGuard {
    prev: Option<SplitHook>,
}

impl fmt::Debug for SplitHookGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SplitHookGuard")
            .field("has_previous", &self.prev.is_some())
            .finish()
    }
}

impl Drop for SplitHookGuard {
    fn drop(&mut self) {
        let prev = self.prev.take();
        CURRENT_HOOK.with(|slot| {
            *slot.borrow_mut() = prev;
        });
        ACTIVE_HOOKS.fetch_sub(1, Ordering::Release);
    }
}

/// Installs a scoped async split hook on the current thread.
pub fn install_async<F, Fut>(hook: F) -> SplitHookGuard
where
    F: Fn(&'static str) -> Fut + 'static,
    Fut: Future<Output = Result<(), SplitError>> + 'static,
{
    install_hook(Rc::new(move |name| Box::pin(hook(name))))
}

/// Installs a scoped synchronous split hook on the current thread.
pub fn install<F>(hook: F) -> SplitHookGuard
where
    F: Fn(&'static str) -> Result<(), SplitError> + 'static,
{
    install_async(move |name| {
        let res = hook(name);
        async move { res }
    })
}

fn install_hook(hook: SplitHook) -> SplitHookGuard {
    ACTIVE_HOOKS.fetch_add(1, Ordering::AcqRel);
    let prev = CURRENT_HOOK.with(|slot| slot.borrow_mut().replace(hook));
    SplitHookGuard { prev }
}

/// Returns `true` if a scoped split hook is installed on the current thread.
#[inline]
pub fn is_installed() -> bool {
    ACTIVE_HOOKS.load(Ordering::Acquire) != 0
        && CURRENT_HOOK.with(|slot| slot.borrow().is_some())
}

#[inline]
fn start_hook(logical_name: &'static str) -> Option<SplitHookFuture> {
    if ACTIVE_HOOKS.load(Ordering::Acquire) == 0 {
        return None;
    }
    // Clone the `Rc` and drop the `RefCell` borrow before invoking the hook or awaiting.
    let hook = CURRENT_HOOK.with(|slot| slot.borrow().clone());
    hook.map(|h| h(logical_name))
}

/// Runs any active scoped split hook for `logical_name` without executing a body.
#[inline]
pub async fn check(logical_name: &'static str) -> Result<(), SplitError> {
    if let Some(fut) = start_hook(logical_name) {
        fut.await?;
    }
    Ok(())
}

/// Dispatches a `#[rune::split]` function body through any installed scoped hook.
///
/// When no hook is installed, performs one atomic load and directly awaits `body()`.
/// When an installed hook returns `Err(err)`, `body` is never invoked.
#[inline]
pub async fn dispatch<T, F, Fut>(logical_name: &'static str, body: F) -> Result<T, SplitError>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = T>,
{
    if let Some(fut) = start_hook(logical_name) {
        fut.await?;
    }
    Ok(body().await)
}