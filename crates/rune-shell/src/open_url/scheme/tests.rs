use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use super::*;

fn poll_once<F: Future + Unpin>(mut fut: F) -> Option<F::Output> {
    let mut cx = Context::from_waker(Waker::noop());
    match Pin::new(&mut fut).poll(&mut cx) {
        Poll::Ready(out) => Some(out),
        Poll::Pending => None,
    }
}

#[test]
fn free_functions_reject_invalid_schemes_without_app() {
    for bad in ["", "1bad", "not a scheme", "myapp://"] {
        assert_eq!(url_scheme_status_blocking(bad), Err(UrlSchemeError::Invalid), "{bad:?}");
        assert_eq!(register_url_scheme_blocking(bad), Err(UrlSchemeError::Invalid), "{bad:?}");
        assert_eq!(claim_url_scheme_blocking(bad), Err(UrlSchemeError::Invalid), "{bad:?}");
        assert_eq!(restore_url_scheme_blocking(bad, None), Err(UrlSchemeError::Invalid), "{bad:?}");
        assert_eq!(unregister_url_scheme_blocking(bad), Err(UrlSchemeError::Invalid), "{bad:?}");
    }
    assert_eq!(poll_once(url_scheme_status("1bad")), Some(Err(UrlSchemeError::Invalid)));
    assert_eq!(poll_once(unregister_url_scheme("1bad")), Some(Err(UrlSchemeError::Invalid)));
}

#[cfg(all(feature = "desktop-shell", any(target_os = "windows", target_os = "linux")))]
#[test]
fn free_functions_query_and_noop_unregister_without_app() {
    let scheme = "rune-unregistered-probe-11288";
    let status = url_scheme_status_blocking(scheme).expect("query unregistered scheme");
    assert!(!status.handler.as_ref().is_some_and(|h| h.is_current_app));
    let outcome = unregister_url_scheme_blocking(scheme);
    assert!(
        matches!(
            outcome,
            Ok(UrlSchemeRestore::NotCurrentDefault) | Err(UrlSchemeError::Unsupported(_))
        ),
        "unexpected unregister outcome: {outcome:?}"
    );
}
