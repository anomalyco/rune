//! Runtime feed-channel switching orchestration for [`super::UpdaterService`].

#![forbid(unsafe_code)]

use std::sync::Arc;

use crate::feed::{ChannelSwitch, Feed, is_valid_channel_segment};
use crate::machine::{self, Attempt, Event, Plan, State, View};

use super::UpdaterService;
use super::worker::{Answer, ChannelSwitchPayload, PendingChannelSwitch, Ticket};

impl UpdaterService {
    /// Switches this updater's feed channel at runtime using the active [`Feed`]'s
    /// [`Feed::with_channel`] implementation, cancels any in-progress check/stage attempt,
    /// discards staged artifacts from a different channel, updates `snapshot().channel`
    /// immediately, and enqueues a fresh check returning its [`Ticket`].
    pub fn set_feed_channel(
        &mut self,
        channel: impl Into<String>,
        switch: ChannelSwitch,
    ) -> Ticket {
        self.set_feed_channel_with(channel, switch, None)
    }

    /// Like [`Self::set_feed_channel`], optionally supplying an explicit replacement [`Feed`]
    /// instead of synthesizing one via [`Feed::with_channel`].
    ///
    /// Fails closed cleanly on the returned [`Ticket`] without mutating the active feed or
    /// disturbing an existing `Ready` update if `channel` is invalid, a restart handoff is already
    /// in progress, or neither `feed` nor [`Feed::with_channel`] produces a replacement feed.
    pub fn set_feed_channel_with(
        &mut self,
        channel: impl Into<String>,
        switch: ChannelSwitch,
        feed: Option<Arc<dyn Feed>>,
    ) -> Ticket {
        let next_channel = channel.into();
        if !is_valid_channel_segment(&next_channel) {
            return self.resolve_immediate_error(format!("Invalid feed channel: {next_channel:?}"));
        }
        match &self.state {
            State::Disposed(_) | State::Disabled => {
                let t = self.ticket();
                self.dispatch(Event::CheckRequested(t));
                return t;
            }
            State::Installing {
                plan: Plan::Restarting { .. } | Plan::Quitting,
                ..
            } => {
                return self.resolve_immediate_error(
                    "Cannot switch feed channel while an update restart is in progress".to_owned(),
                );
            }
            State::Starting { .. } => {
                let t = self.ticket();
                let previous_channel = self
                    .pending_channel_switch
                    .take()
                    .map(|prev| {
                        if !self.own.remove(&prev.ticket) {
                            self.answers
                                .insert(prev.ticket, Answer::Checked(View::Idle));
                            self.revision += 1;
                        }
                        prev.previous_channel
                    })
                    .unwrap_or_else(|| self.snapshot.channel.clone());
                if self.snapshot.channel != next_channel {
                    self.snapshot.channel = next_channel.clone();
                    self.revision += 1;
                }
                self.pending_channel_switch = Some(PendingChannelSwitch {
                    ticket: t,
                    previous_channel,
                    payload: ChannelSwitchPayload {
                        channel: next_channel,
                        previous_channel: String::new(),
                        switch,
                        feed,
                    },
                });
                return t;
            }
            _ => {}
        }

        // Pre-validate replacement feed availability BEFORE cancelling in-flight work or tearing
        // down an existing Ready state and persisted readiness.
        let resolved_feed = if let Some(platform) = self.platform.get() {
            match platform.resolve_feed_channel(&next_channel, switch, feed.as_ref()) {
                Some(Ok(resolved)) => Some(resolved),
                Some(Err(err)) => return self.resolve_immediate_error(err),
                None => feed,
            }
        } else {
            feed
        };

        let t = self.ticket();
        let previous_channel = self.snapshot.channel.clone();
        self.begin_channel_switch(
            t,
            ChannelSwitchPayload {
                channel: next_channel,
                previous_channel,
                switch,
                feed: resolved_feed,
            },
        );
        t
    }

    fn resolve_immediate_error(&mut self, msg: String) -> Ticket {
        let t = self.ticket();
        self.answers.insert(t, Answer::Checked(View::Error(msg)));
        self.revision += 1;
        t
    }

    pub(super) fn begin_channel_switch(
        &mut self,
        ticket: Ticket,
        payload: ChannelSwitchPayload,
    ) {
        self.stage_backoff.reset();
        self.checked_digest = None;
        self.staged_digest = None;
        self.pending_staged_digest = None;
        self.auto_install_attempted = None;
        self.pending_quit_attempt = None;
        if self.snapshot.channel != payload.channel {
            self.snapshot.channel = payload.channel.clone();
            self.revision += 1;
        }
        self.pending_channel_job = Some(payload);
        self.dispatch(Event::ChannelSwitchRequested(ticket));
        // Defensive cleanup in case the transition did not emit `Effect::Check`.
        self.pending_channel_job = None;
    }

    pub(super) fn flush_pending_channel_switch(&mut self) {
        let Some(mut pending) = self.pending_channel_switch.take() else {
            return;
        };
        if let Some(platform) = self.platform.get() {
            match platform.resolve_feed_channel(
                &pending.payload.channel,
                pending.payload.switch,
                pending.payload.feed.as_ref(),
            ) {
                Some(Ok(resolved)) => pending.payload.feed = Some(resolved),
                Some(Err(err)) => {
                    if self.snapshot.channel != pending.previous_channel {
                        self.snapshot.channel = pending.previous_channel;
                        self.revision += 1;
                    }
                    if !self.own.remove(&pending.ticket) {
                        self.answers
                            .insert(pending.ticket, Answer::Checked(View::Error(err)));
                        self.revision += 1;
                    }
                    return;
                }
                None => {}
            }
        }
        pending.payload.previous_channel = pending.previous_channel;
        self.begin_channel_switch(pending.ticket, pending.payload);
    }

    pub(super) fn cancel_pending_channel_switch(&mut self, view: View) {
        let Some(pending) = self.pending_channel_switch.take() else {
            return;
        };
        if self.snapshot.channel != pending.previous_channel {
            self.snapshot.channel = pending.previous_channel;
            self.revision += 1;
        }
        if !self.own.remove(&pending.ticket) {
            self.answers.insert(pending.ticket, Answer::Checked(view));
            self.revision += 1;
        }
    }

    pub(super) fn handle_channel_switch_failed(
        &mut self,
        attempt: Attempt,
        active_channel: String,
        err: String,
    ) {
        if machine::active_attempt(&self.state) == Some(attempt)
            && self.snapshot.channel != active_channel
        {
            self.snapshot.channel = active_channel;
            self.revision += 1;
        }
        self.dispatch(Event::CheckFailed(attempt, err));
    }
}
