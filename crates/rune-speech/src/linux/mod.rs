//! Pure-Rust Linux SSIP (`speech-dispatcher`) text-to-speech backend.

#![forbid(unsafe_code)]

#[cfg(target_os = "linux")]
mod session;
pub(crate) mod ssip;
#[cfg(test)]
mod ssip_tests;

#[cfg(target_os = "linux")]
const SHUTDOWN_ACK_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);

#[cfg(target_os = "linux")]
mod client {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    use rune_core::time::Instant;

    use crate::machine::{SpeechBackend, SpeechSink};
    use crate::model::{SpeechError, SpeechOptions, SpeechVoice, UtteranceId};

    use super::SHUTDOWN_ACK_TIMEOUT;
    use super::session::{
        Cmd, Transport, connect_endpoint, reader_loop, try_spawn_speechd, writer_loop,
    };
    use super::ssip::{SsipEndpoint, SsipReply, resolve_endpoint};

    const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
    const REPLY_TIMEOUT: Duration = Duration::from_secs(2);
    const PROBE_RETRY_COOLDOWN: Duration = Duration::from_secs(5);

    struct Connection {
        tx: mpsc::Sender<Cmd>,
        stream: Transport,
        shutting_down: Arc<AtomicBool>,
        disconnected: Arc<AtomicBool>,
        writer: Option<JoinHandle<()>>,
        reader: Option<JoinHandle<()>>,
    }

    enum ConnState {
        Disconnected { last_failed: Option<Instant> },
        Connected(Connection),
    }

    fn join_if_not_current(handle: Option<JoinHandle<()>>) {
        if let Some(h) = handle {
            if h.thread().id() != thread::current().id() {
                let _ok = h.join().is_ok();
            }
        }
    }

    fn teardown_connection(mut conn: Connection) {
        conn.shutting_down.store(true, Ordering::Release);
        drop(conn.tx);
        conn.stream.shutdown_both();
        join_if_not_current(conn.writer.take());
        join_if_not_current(conn.reader.take());
    }

    pub(crate) struct LinuxBackend {
        sink: SpeechSink,
        voices: Arc<Mutex<Arc<[SpeechVoice]>>>,
        conn: Mutex<ConnState>,
        spawn_attempted: AtomicBool,
        endpoint_override: Option<SsipEndpoint>,
        connect_timeout: Duration,
        reply_timeout: Duration,
        probe_retry_cooldown: Duration,
    }

    impl LinuxBackend {
        pub(crate) fn new(sink: SpeechSink) -> Arc<Self> {
            Arc::new(Self {
                sink,
                voices: Arc::new(Mutex::new(Arc::from([]))),
                conn: Mutex::new(ConnState::Disconnected { last_failed: None }),
                spawn_attempted: AtomicBool::new(false),
                endpoint_override: None,
                connect_timeout: CONNECT_TIMEOUT,
                reply_timeout: REPLY_TIMEOUT,
                probe_retry_cooldown: PROBE_RETRY_COOLDOWN,
            })
        }

        #[cfg(test)]
        pub(crate) fn with_endpoint(
            endpoint: SsipEndpoint,
            sink: SpeechSink,
        ) -> Arc<dyn SpeechBackend> {
            Self::with_endpoint_and_timeouts(
                endpoint,
                sink,
                CONNECT_TIMEOUT,
                REPLY_TIMEOUT,
                PROBE_RETRY_COOLDOWN,
            )
        }

        #[cfg(test)]
        pub(crate) fn with_endpoint_and_timeouts(
            endpoint: SsipEndpoint,
            sink: SpeechSink,
            connect_timeout: Duration,
            reply_timeout: Duration,
            probe_retry_cooldown: Duration,
        ) -> Arc<dyn SpeechBackend> {
            Arc::new(Self {
                sink,
                voices: Arc::new(Mutex::new(Arc::from([]))),
                conn: Mutex::new(ConnState::Disconnected { last_failed: None }),
                spawn_attempted: AtomicBool::new(true),
                endpoint_override: Some(endpoint),
                connect_timeout,
                reply_timeout,
                probe_retry_cooldown,
            })
        }

        fn ensure_connected(&self, respect_cooldown: bool) -> Result<(), SpeechError> {
            loop {
                let dead = {
                    let mut guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
                    match &*guard {
                        ConnState::Connected(existing) => {
                            if !existing.disconnected.load(Ordering::Acquire) {
                                return Ok(());
                            }
                            let prev = std::mem::replace(
                                &mut *guard,
                                ConnState::Disconnected { last_failed: None },
                            );
                            match prev {
                                ConnState::Connected(c) => Some(c),
                                ConnState::Disconnected { .. } => None,
                            }
                        }
                        ConnState::Disconnected { last_failed } => {
                            if respect_cooldown
                                && last_failed
                                    .is_some_and(|at| at.elapsed() < self.probe_retry_cooldown)
                            {
                                return Err(SpeechError::Unavailable(
                                    "speech-dispatcher probe recently failed".into(),
                                ));
                            }
                            match self.connect_new() {
                                Ok(conn) => {
                                    *guard = ConnState::Connected(conn);
                                    return Ok(());
                                }
                                Err(err) => {
                                    *guard = ConnState::Disconnected {
                                        last_failed: Some(rune_core::time::now()),
                                    };
                                    return Err(err);
                                }
                            }
                        }
                    }
                };
                if let Some(dead) = dead {
                    teardown_connection(dead);
                }
            }
        }

        fn connect_new(&self) -> Result<Connection, SpeechError> {
            let stream = self.open_transport()?;
            let reader_stream = stream
                .try_clone()
                .map_err(|e| SpeechError::Unavailable(format!("clone speechd stream: {e}")))?;
            let writer_stream = stream
                .try_clone()
                .map_err(|e| SpeechError::Unavailable(format!("clone speechd stream: {e}")))?;
            writer_stream.set_write_timeout(Some(self.reply_timeout));

            let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
            let (reply_tx, reply_rx) = mpsc::channel::<SsipReply>();
            let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), SpeechError>>(1);
            let msg_map = Arc::new(Mutex::new(HashMap::<u64, UtteranceId>::new()));
            let pending_id = Arc::new(Mutex::new(None::<UtteranceId>));
            let shutting_down = Arc::new(AtomicBool::new(false));
            let disconnected = Arc::new(AtomicBool::new(false));

            let r_map = msg_map.clone();
            let r_pending = pending_id.clone();
            let r_shut = shutting_down.clone();
            let r_disc = disconnected.clone();
            let r_sink = self.sink.clone();
            let reader = thread::Builder::new()
                .name("rune-speech-ssip-read".into())
                .spawn(move || {
                    reader_loop(reader_stream, reply_tx, r_map, r_pending, r_shut, r_disc, r_sink)
                })
                .map_err(|e| SpeechError::Unavailable(format!("spawn SSIP reader: {e}")))?;

            let w_voices = self.voices.clone();
            let w_sink = self.sink.clone();
            let w_disc = disconnected.clone();
            let w_timeout = self.reply_timeout;
            let writer = thread::Builder::new()
                .name("rune-speech-ssip-write".into())
                .spawn(move || {
                    writer_loop(
                        writer_stream,
                        cmd_rx,
                        reply_rx,
                        pending_id,
                        w_voices,
                        w_disc,
                        w_sink,
                        ready_tx,
                        w_timeout,
                    )
                })
                .map_err(|e| SpeechError::Unavailable(format!("spawn SSIP writer: {e}")))?;

            let ready_wait = self.reply_timeout + Duration::from_millis(100);
            match ready_rx.recv_timeout(ready_wait) {
                Ok(Ok(())) => Ok(Connection {
                    tx: cmd_tx,
                    stream,
                    shutting_down,
                    disconnected,
                    writer: Some(writer),
                    reader: Some(reader),
                }),
                Ok(Err(err)) => {
                    shutting_down.store(true, Ordering::Release);
                    drop(cmd_tx);
                    stream.shutdown_both();
                    join_if_not_current(Some(writer));
                    join_if_not_current(Some(reader));
                    Err(err)
                }
                Err(_) => {
                    shutting_down.store(true, Ordering::Release);
                    // Drop `cmd_tx` BEFORE joining `writer` so it exits `cmd_rx.recv()` if
                    // handshake completed right as `recv_timeout` expired.
                    drop(cmd_tx);
                    stream.shutdown_both();
                    join_if_not_current(Some(writer));
                    join_if_not_current(Some(reader));
                    Err(SpeechError::Unavailable(
                        "speech-dispatcher handshake timed out".into(),
                    ))
                }
            }
        }

        fn open_transport(&self) -> Result<Transport, SpeechError> {
            let endpoint = if let Some(ep) = &self.endpoint_override {
                ep.clone()
            } else {
                let speechd_addr = rune_core::env::var("SPEECHD_ADDRESS");
                let xdg = rune_core::env::var("XDG_RUNTIME_DIR");
                let home = rune_core::env::var("HOME");
                resolve_endpoint(speechd_addr.as_deref(), xdg.as_deref(), home.as_deref())
                    .ok_or_else(|| {
                        SpeechError::Unavailable("no speech-dispatcher socket path found".into())
                    })?
            };

            if let Ok(t) = connect_endpoint(&endpoint, self.connect_timeout) {
                return Ok(t);
            }

            // Single bounded `speech-dispatcher --spawn` fallback for Unix sockets.
            if matches!(endpoint, SsipEndpoint::Unix(_))
                && !self.spawn_attempted.swap(true, Ordering::AcqRel)
            {
                try_spawn_speechd();
                if let Ok(t) = connect_endpoint(&endpoint, self.connect_timeout) {
                    return Ok(t);
                }
            }

            Err(SpeechError::Unavailable(
                "speech-dispatcher is not running or installed".into(),
            ))
        }

        fn send_cmd(&self, mut cmd: Cmd) -> Result<(), SpeechError> {
            for attempt in 0..2 {
                self.ensure_connected(false)?;
                let dead = {
                    let mut guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
                    let returned = match &*guard {
                        ConnState::Connected(conn) => {
                            if conn.disconnected.load(Ordering::Acquire) {
                                cmd
                            } else {
                                match conn.tx.send(cmd) {
                                    Ok(()) => return Ok(()),
                                    Err(mpsc::SendError(returned)) => returned,
                                }
                            }
                        }
                        ConnState::Disconnected { .. } => {
                            return Err(SpeechError::Unavailable(
                                "speech-dispatcher disconnected".into(),
                            ));
                        }
                    };
                    cmd = returned;
                    if attempt == 1 {
                        return Err(SpeechError::Unavailable(
                            "speech-dispatcher worker stopped".into(),
                        ));
                    }
                    let prev = std::mem::replace(
                        &mut *guard,
                        ConnState::Disconnected { last_failed: None },
                    );
                    match prev {
                        ConnState::Connected(c) => Some(c),
                        ConnState::Disconnected { .. } => None,
                    }
                };
                if let Some(dead) = dead {
                    teardown_connection(dead);
                }
            }
            Err(SpeechError::Unavailable("speech-dispatcher worker stopped".into()))
        }
    }

    impl SpeechBackend for LinuxBackend {
        fn is_available(&self) -> bool {
            self.ensure_connected(true).is_ok()
        }

        fn voices(&self) -> Arc<[SpeechVoice]> {
            let _ok = self.ensure_connected(true).is_ok();
            self.voices.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }

        fn refresh_voices(&self) {
            let _ok = self.send_cmd(Cmd::RefreshVoices).is_ok();
        }

        fn speak_utterance(
            &self,
            id: UtteranceId,
            text: &str,
            options: &SpeechOptions,
        ) -> Result<(), SpeechError> {
            self.send_cmd(Cmd::Speak {
                id,
                text: text.to_owned(),
                options: options.clone(),
            })
        }

        fn pause(&self) -> Result<(), SpeechError> {
            self.send_cmd(Cmd::Pause)
        }

        fn resume(&self) -> Result<(), SpeechError> {
            self.send_cmd(Cmd::Resume)
        }

        fn stop(&self) {
            let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            if let ConnState::Connected(conn) = &*guard {
                if !conn.disconnected.load(Ordering::Acquire) {
                    let _ok = conn.tx.send(Cmd::Stop).is_ok();
                }
            }
        }

        fn shutdown(&self) {
            let prev = {
                let mut guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
                std::mem::replace(&mut *guard, ConnState::Disconnected { last_failed: None })
            };
            let ConnState::Connected(mut conn) = prev else {
                return;
            };
            conn.shutting_down.store(true, Ordering::Release);
            let (done_tx, done_rx) = mpsc::sync_channel::<()>(1);
            let sent = conn.tx.send(Cmd::Shutdown(done_tx)).is_ok();
            let on_writer = conn
                .writer
                .as_ref()
                .is_some_and(|w| w.thread().id() == thread::current().id());
            // Allow `writer_loop` to send and flush `CANCEL SELF` + `QUIT` before closing socket.
            if sent && !on_writer {
                let _ok = done_rx.recv_timeout(SHUTDOWN_ACK_TIMEOUT).is_ok();
            }
            drop(conn.tx);
            conn.stream.shutdown_both();
            join_if_not_current(conn.writer.take());
            join_if_not_current(conn.reader.take());
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) use client::LinuxBackend;
