//! Retrying, validating fetch of one byte range into the chunk cache for [`HttpRangeStream`].

use super::super::RemoteError;
use super::super::fetch::{FetchErrorKind, FetchMethod, StepError, fetch_following_redirects, is_retryable_status};
use super::super::protocol::{ByteRange, ValidatedRangeBody, parse_retry_after_secs, validate_range_response};
use super::super::state::{ReconnectDecision, sleep_with_cancel};
use super::{FetchedSpan, HttpRangeStream, populate_cache_from_span};
use crate::lock::lock;
use std::time::Duration;

impl HttpRangeStream {
    pub(super) fn fetch_and_cache_range(&self, range: ByteRange) -> Result<FetchedSpan, RemoteError> {
        let max_fetch = self.inner.config.max_single_fetch_bytes as u64;
        if range.len() > max_fetch {
            return Err(RemoteError::PayloadTooLarge { actual: range.len(), limit: max_fetch });
        }

        let total_needed = usize::try_from(range.len())
            .map_err(|_| RemoteError::PayloadTooLarge { actual: range.len(), limit: max_fetch })?;
        let mut assembled = Vec::with_capacity(total_needed);
        let mut cursor = range.start();
        let mut partial_segments: u32 = 0;
        let max_partial_segments: u32 =
            u32::try_from((range.len() / 1024).clamp(16, 256)).unwrap_or(256);
        let mut read_attempt: u32 = 0;
        let read_started_ms = self.inner.clock.now_ms();

        while cursor <= range.end() {
            if self.is_cancelled() {
                return Err(RemoteError::Cancelled);
            }

            let sub_range = ByteRange::new(cursor, range.end())?;
            let (url, headers, if_range, changed) = {
                let mut st = lock(&self.inner.state);
                let changed = st.transport.begin_fetch();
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

            let step = fetch_following_redirects(
                self.inner.fetcher.as_ref(),
                &self.inner.config,
                FetchMethod::Get,
                Some(sub_range),
                url,
                headers,
                if_range,
            );

            let transient: Option<(String, Option<Duration>)> = match step {
                Ok(outcome) => {
                    if is_retryable_status(outcome.response.status) {
                        let retry_after = outcome.response.header("retry-after").and_then(|v| {
                            parse_retry_after_secs(v, self.inner.config.reconnect.max_retry_after)
                        });
                        Some((format!("HTTP {}", outcome.response.status), retry_after))
                    } else {
                        let validated_res = validate_range_response(
                            outcome.response.status,
                            &outcome.response.headers,
                            outcome.response.body,
                            sub_range,
                            Some(self.inner.total_len),
                            self.inner.config.max_single_fetch_bytes,
                            self.inner.config.max_full_response_bytes,
                            self.inner.config.require_range_support,
                        );
                        let (validated, incoming) = match validated_res {
                            Ok(pair) => pair,
                            Err(err) => {
                                let mut st = lock(&self.inner.state);
                                if matches!(
                                    err,
                                    RemoteError::ValidatorMismatch { .. }
                                        | RemoteError::SizeMismatch { .. }
                                ) {
                                    st.cache.invalidate_all();
                                }
                                let _changed = st.transport.on_fatal_error(err.to_string());
                                drop(st);
                                self.wake();
                                return Err(err);
                            }
                        };

                        {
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
                        }

                        match validated {
                            ValidatedRangeBody::Partial { bytes, truncated, .. } => {
                                if bytes.is_empty() {
                                    Some(("empty 206 partial payload".into(), None))
                                } else {
                                    let got = bytes.len() as u64;
                                    assembled.extend_from_slice(&bytes);
                                    cursor = cursor.saturating_add(got);
                                    partial_segments = partial_segments.saturating_add(1);

                                    if truncated {
                                        Some((
                                            "truncated 206 partial response; retrying remainder"
                                                .into(),
                                            None,
                                        ))
                                    } else {
                                        read_attempt = 0;
                                        let changed =
                                            lock(&self.inner.state).transport.on_success(got);
                                        if changed {
                                            self.wake();
                                        }
                                        if cursor <= range.end()
                                            && partial_segments >= max_partial_segments
                                        {
                                            let err = RemoteError::InvalidRange(format!(
                                                "exceeded {max_partial_segments} partial-range segments"
                                            ));
                                            let _changed = lock(&self.inner.state)
                                                .transport
                                                .on_fatal_error(err.to_string());
                                            self.wake();
                                            return Err(err);
                                        }
                                        None
                                    }
                                }
                            }
                            ValidatedRangeBody::Full { bytes } => {
                                let changed = {
                                    let mut st = lock(&self.inner.state);
                                    populate_cache_from_span(&mut st.cache, 0, &bytes);
                                    st.transport.on_success(bytes.len() as u64)
                                };
                                if changed {
                                    self.wake();
                                }
                                return Ok(FetchedSpan { start: 0, bytes });
                            }
                            ValidatedRangeBody::Unsatisfiable { .. } => {
                                let err = RemoteError::InvalidRange(format!(
                                    "server returned 416 Range Not Satisfiable for {sub_range}"
                                ));
                                let _changed = lock(&self.inner.state)
                                    .transport
                                    .on_fatal_error(err.to_string());
                                self.wake();
                                return Err(err);
                            }
                        }
                    }
                }
                Err(StepError::Fatal(err)) => {
                    let err = *err;
                    let _changed =
                        lock(&self.inner.state).transport.on_fatal_error(err.to_string());
                    self.wake();
                    return Err(err);
                }
                Err(StepError::Transport(fetch_err)) => {
                    let fetch_err = *fetch_err;
                    if fetch_err.kind == FetchErrorKind::Cancelled {
                        return Err(RemoteError::Cancelled);
                    }
                    if !fetch_err.retryable {
                        let err = RemoteError::Transport(fetch_err.message);
                        let _changed =
                            lock(&self.inner.state).transport.on_fatal_error(err.to_string());
                        self.wake();
                        return Err(err);
                    }
                    Some((fetch_err.message, None))
                }
            };

            if let Some((reason, retry_after)) = transient {
                read_attempt = read_attempt.saturating_add(1);
                let now_ms = self.inner.clock.now_ms();
                let decision = {
                    let mut st = lock(&self.inner.state);
                    let cached_avail = st.cache.has_cached_chunks();
                    st.transport.on_transient_failure(
                        now_ms,
                        read_started_ms,
                        read_attempt,
                        retry_after,
                        cached_avail,
                    )
                };
                self.wake();

                match decision {
                    ReconnectDecision::Retry { backoff, .. } => {
                        if !sleep_with_cancel(
                            self.inner.clock.as_ref(),
                            backoff,
                            &self.inner.cancelled,
                        ) {
                            return Err(RemoteError::Cancelled);
                        }
                    }
                    ReconnectDecision::GiveUp { offline_elapsed_ms } => {
                        return Err(RemoteError::Offline { reason, offline_elapsed_ms });
                    }
                }
            }
        }

        {
            let mut st = lock(&self.inner.state);
            populate_cache_from_span(&mut st.cache, range.start(), &assembled);
        }

        Ok(FetchedSpan { start: range.start(), bytes: assembled })
    }
}
