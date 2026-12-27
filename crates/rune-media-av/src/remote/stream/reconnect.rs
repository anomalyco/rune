//! Offline reconnect probing for [`HttpRangeStream`].

use super::super::RemoteError;
use super::super::fetch::{FetchErrorKind, FetchMethod, StepError, fetch_following_redirects, is_retryable_status};
use super::super::protocol::{
    ByteRange, ResourceValidators, ValidatedRangeBody, parse_retry_after_secs, validate_range_response,
};
use super::super::state::TransportState;
use super::HttpRangeStream;
use crate::lock::lock;

impl HttpRangeStream {
    /// Probes origin reachability after an offline drop, transitioning [`TransportState`] back to
    /// [`TransportState::Connected`] on success.
    pub fn probe_reconnect(&self) -> Result<TransportState, RemoteError> {
        if self.is_cancelled() {
            return Err(RemoteError::Cancelled);
        }
        let now_ms = self.inner.clock.now_ms();
        let (url, headers, if_range, changed) = {
            let mut st = lock(&self.inner.state);
            let changed = st.transport.begin_reconnect_probe(now_ms);
            (
                st.current_url.clone(),
                st.headers.clone(),
                st.validators.if_range_value().map(str::to_owned),
                changed,
            )
        };
        if changed {
            self.wake();
        }

        let probe_range = if self.inner.total_len > 0 {
            Some(ByteRange::new(0, 0)?)
        } else {
            None
        };
        let method = if probe_range.is_some() { FetchMethod::Get } else { FetchMethod::Head };

        match fetch_following_redirects(
            self.inner.fetcher.as_ref(),
            &self.inner.config,
            method,
            probe_range,
            url,
            headers,
            if_range,
        ) {
            Ok(outcome) => {
                if is_retryable_status(outcome.response.status) {
                    let retry_after = outcome.response.header("retry-after").and_then(|v| {
                        parse_retry_after_secs(v, self.inner.config.reconnect.max_retry_after)
                    });
                    let mut st = lock(&self.inner.state);
                    let cached_avail = st.cache.has_cached_chunks();
                    let _decision = st.transport.on_transient_failure(
                        self.inner.clock.now_ms(),
                        now_ms,
                        1,
                        retry_after,
                        cached_avail,
                    );
                    let state = st.transport.state().clone();
                    drop(st);
                    self.wake();
                    return Ok(state);
                }

                if let Some(range) = probe_range {
                    let (validated, incoming) = validate_range_response(
                        outcome.response.status,
                        &outcome.response.headers,
                        outcome.response.body,
                        range,
                        Some(self.inner.total_len),
                        self.inner.config.max_single_fetch_bytes,
                        self.inner.config.max_full_response_bytes,
                        self.inner.config.require_range_support,
                    )?;
                    let mut st = lock(&self.inner.state);
                    if let Err(mismatch) = st.validators.verify_and_merge(&incoming) {
                        st.cache.invalidate_all();
                        let _changed = st.transport.on_fatal_error(mismatch.to_string());
                        drop(st);
                        self.wake();
                        return Err(mismatch);
                    }
                    if let Some(perm_url) = outcome.permanent_url {
                        st.current_url = perm_url;
                        st.headers = outcome.effective_headers;
                    }
                    let got = match &validated {
                        ValidatedRangeBody::Partial { bytes, .. }
                        | ValidatedRangeBody::Full { bytes } => bytes.len() as u64,
                        ValidatedRangeBody::Unsatisfiable { .. } => 0,
                    };
                    let _changed = st.transport.on_success(got);
                    let state = st.transport.state().clone();
                    drop(st);
                    self.wake();
                    Ok(state)
                } else if outcome.response.status == 200 {
                    let incoming = ResourceValidators::from_headers(&outcome.response.headers);
                    let mut st = lock(&self.inner.state);
                    if let Err(mismatch) = st.validators.verify_and_merge(&incoming) {
                        st.cache.invalidate_all();
                        let _changed = st.transport.on_fatal_error(mismatch.to_string());
                        drop(st);
                        self.wake();
                        return Err(mismatch);
                    }
                    if let Some(perm_url) = outcome.permanent_url {
                        st.current_url = perm_url;
                        st.headers = outcome.effective_headers;
                    }
                    let _changed = st.transport.on_success(0);
                    let state = st.transport.state().clone();
                    drop(st);
                    self.wake();
                    Ok(state)
                } else {
                    Err(RemoteError::HttpStatus { status: outcome.response.status })
                }
            }
            Err(StepError::Fatal(err)) => {
                let err = *err;
                let _changed = lock(&self.inner.state).transport.on_fatal_error(err.to_string());
                self.wake();
                Err(err)
            }
            Err(StepError::Transport(fetch_err)) => {
                let fetch_err = *fetch_err;
                if !fetch_err.retryable {
                    let err = if fetch_err.kind == FetchErrorKind::Cancelled {
                        RemoteError::Cancelled
                    } else {
                        RemoteError::Transport(fetch_err.message)
                    };
                    let _changed =
                        lock(&self.inner.state).transport.on_fatal_error(err.to_string());
                    self.wake();
                    return Err(err);
                }
                let mut st = lock(&self.inner.state);
                let cached_avail = st.cache.has_cached_chunks();
                let _decision = st.transport.on_transient_failure(
                    self.inner.clock.now_ms(),
                    now_ms,
                    1,
                    None,
                    cached_avail,
                );
                let state = st.transport.state().clone();
                drop(st);
                self.wake();
                Ok(state)
            }
        }
    }
}
