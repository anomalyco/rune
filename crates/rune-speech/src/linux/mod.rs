//! Pure-Rust Linux SSIP (`speech-dispatcher`) text-to-speech backend.

#![forbid(unsafe_code)]

pub(crate) mod ssip;
#[cfg(test)]
mod ssip_tests;

#[cfg(target_os = "linux")]
mod client {
    use std::collections::HashMap;
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
    use std::os::unix::net::UnixStream;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, PoisonError, mpsc};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    use crate::machine::{SpeechBackend, SpeechSink};
    use crate::model::{SpeechError, SpeechOptions, SpeechVoice, UtteranceId};

    use super::ssip::{
        SsipEndpoint, SsipEvent, SsipMessage, SsipParser, SsipReply, build_ssml_with_marks,
        dot_stuff_payload, map_pitch, map_rate, map_volume, parse_voice_list, parse_word_mark,
        resolve_endpoint, sanitize_command_arg,
    };

    const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
    const REPLY_TIMEOUT: Duration = Duration::from_secs(2);
    const SHUTDOWN_ACK_TIMEOUT: Duration = Duration::from_millis(500);
    const SPAWN_WAIT_BUDGET: Duration = Duration::from_millis(500);

    enum Transport {
        Unix(UnixStream),
        Tcp(TcpStream),
    }

    impl Transport {
        fn try_clone(&self) -> io::Result<Self> {
            match self {
                Self::Unix(s) => s.try_clone().map(Self::Unix),
                Self::Tcp(s) => s.try_clone().map(Self::Tcp),
            }
        }

        fn set_write_timeout(&self, timeout: Option<Duration>) {
            match self {
                Self::Unix(s) => { let _ok = s.set_write_timeout(timeout).is_ok(); }
                Self::Tcp(s) => { let _ok = s.set_write_timeout(timeout).is_ok(); }
            }
        }

        fn shutdown_both(&self) {
            match self {
                Self::Unix(s) => { let _ok = s.shutdown(Shutdown::Both).is_ok(); }
                Self::Tcp(s) => { let _ok = s.shutdown(Shutdown::Both).is_ok(); }
            }
        }
    }

    impl Read for Transport {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match self {
                Self::Unix(s) => s.read(buf),
                Self::Tcp(s) => s.read(buf),
            }
        }
    }

    impl Write for Transport {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            match self {
                Self::Unix(s) => s.write(buf),
                Self::Tcp(s) => s.write(buf),
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            match self {
                Self::Unix(s) => s.flush(),
                Self::Tcp(s) => s.flush(),
            }
        }
    }

    pub(super) enum Cmd {
        Speak { id: UtteranceId, text: String, options: SpeechOptions },
        Pause,
        Resume,
        Stop,
        RefreshVoices,
        Shutdown(mpsc::SyncSender<()>),
    }

    pub(super) struct Connection {
        tx: mpsc::Sender<Cmd>,
        stream: Transport,
        shutting_down: Arc<AtomicBool>,
        pub(super) disconnected: Arc<AtomicBool>,
        pub(super) writer: Option<JoinHandle<()>>,
        pub(super) reader: Option<JoinHandle<()>>,
    }

    fn join_if_not_current(handle: Option<JoinHandle<()>>) { if let Some(h) = handle && h.thread().id() != thread::current().id() { let _ok = h.join().is_ok(); } }

    /// Shuts down and joins `dead` without setting `shutting_down` so `reader_loop` EOF still
    /// reports `on_failed`. Must be called unlocked; drops `tx` before joining `writer`.
    fn teardown_connection(mut dead: Connection) {
        drop(dead.tx); dead.stream.shutdown_both();
        join_if_not_current(dead.writer.take()); join_if_not_current(dead.reader.take());
    }

    #[derive(Default)]
    pub(super) struct ConnSlot { pub(super) active: Option<Connection>, pub(super) retired: Vec<JoinHandle<()>> }
    impl ConnSlot {
        fn on_worker(&self, cur: thread::ThreadId) -> bool {
            let is_cur = |h: &Option<JoinHandle<()>>| h.as_ref().is_some_and(|h| h.thread().id() == cur);
            self.active.as_ref().is_some_and(|c| is_cur(&c.writer) || is_cur(&c.reader))
                || self.retired.iter().any(|h| h.thread().id() == cur)
        }
    }
    fn join_all(handles: Vec<JoinHandle<()>>) { for h in handles { join_if_not_current(Some(h)); } }
    fn retire_handles(dead: &mut Connection, retired: &mut Vec<JoinHandle<()>>) { retired.extend(dead.writer.take().into_iter().chain(dead.reader.take())); }
    /// Drains `slot.retired` for external callers; on worker threads reaps only already-finished
    /// peer handles (`is_finished`, Rust 1.61+) and defers self and live workers.
    pub(super) fn take_joinable(slot: &mut ConnSlot) -> Vec<JoinHandle<()>> {
        let me = thread::current().id();
        if !slot.on_worker(me) { return std::mem::take(&mut slot.retired); }
        let is_ready = |h: &JoinHandle<()>| h.thread().id() != me && h.is_finished();
        if !slot.retired.iter().any(is_ready) { return Vec::new(); }
        let (ready, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut slot.retired).into_iter().partition(is_ready);
        slot.retired = kept; ready
    }

    /// Marks `disconnected`, removes the matching active `Connection` (`Arc::ptr_eq`), and stashes
    /// its `writer` then `reader` handles into `retired` so teardown runs unlocked.
    pub(super) fn detach_conn(conn_slot: &Mutex<ConnSlot>, disconnected: &Arc<AtomicBool>) -> Option<Connection> {
        let mut guard = conn_slot.lock().unwrap_or_else(|e| e.into_inner());
        disconnected.store(true, Ordering::Release);
        if !guard.active.as_ref().is_some_and(|c| Arc::ptr_eq(&c.disconnected, disconnected)) { return None; }
        let mut dead = guard.active.take()?;
        retire_handles(&mut dead, &mut guard.retired);
        Some(dead)
    }

    /// Sends `cmd` while holding `conn_slot` if live; returns `cmd` untouched when disconnected.
    pub(super) fn try_send_on_slot(conn_slot: &Mutex<ConnSlot>, cmd: Cmd) -> Result<(), (Cmd, &'static str)> {
        let guard = conn_slot.lock().unwrap_or_else(|e| e.into_inner());
        let Some(conn) = guard.active.as_ref().filter(|c| !c.disconnected.load(Ordering::Acquire)) else {
            return Err((cmd, "speech-dispatcher disconnected"));
        };
        conn.tx.send(cmd).map_err(|mpsc::SendError(returned)| {
            conn.disconnected.store(true, Ordering::Release);
            (returned, "speech-dispatcher worker stopped")
        })
    }

    #[cfg(test)]
    pub(super) fn new_test_conn(stream: UnixStream) -> (Connection, mpsc::Receiver<Cmd>, Arc<AtomicBool>) {
        let (tx, rx) = mpsc::channel();
        let disconnected = Arc::new(AtomicBool::new(false));
        let conn = Connection { tx, stream: Transport::Unix(stream), shutting_down: Arc::new(AtomicBool::new(false)), disconnected: disconnected.clone(), writer: None, reader: None };
        (conn, rx, disconnected)
    }

    pub(crate) struct LinuxBackend {
        sink: SpeechSink,
        voices: Arc<Mutex<Arc<[SpeechVoice]>>>,
        voices_loaded: AtomicBool,
        conn: Arc<Mutex<ConnSlot>>,
        spawn_attempted: AtomicBool,
        endpoint_override: Option<SsipEndpoint>,
        reply_timeout: Duration,
    }

    impl LinuxBackend {
        pub(crate) fn new(sink: SpeechSink) -> Arc<Self> {
            Arc::new(Self {
                sink, voices: Arc::new(Mutex::new(Arc::from([]))), voices_loaded: AtomicBool::new(false), conn: Arc::new(Mutex::new(ConnSlot::default())),
                spawn_attempted: AtomicBool::new(false), endpoint_override: None, reply_timeout: REPLY_TIMEOUT,
            })
        }

        #[cfg(test)]
        pub(crate) fn with_endpoint(endpoint: SsipEndpoint, sink: SpeechSink) -> Arc<dyn SpeechBackend> {
            Self::with_endpoint_and_timeout(endpoint, REPLY_TIMEOUT, sink)
        }

        #[cfg(test)]
        pub(crate) fn with_endpoint_and_timeout(endpoint: SsipEndpoint, reply_timeout: Duration, sink: SpeechSink) -> Arc<dyn SpeechBackend> {
            Self::with_endpoint_and_timeout_arc(endpoint, reply_timeout, sink)
        }

        #[cfg(test)]
        pub(super) fn with_endpoint_and_timeout_arc(endpoint: SsipEndpoint, reply_timeout: Duration, sink: SpeechSink) -> Arc<Self> {
            Arc::new(Self {
                sink, voices: Arc::new(Mutex::new(Arc::from([]))), voices_loaded: AtomicBool::new(false), conn: Arc::new(Mutex::new(ConnSlot::default())),
                spawn_attempted: AtomicBool::new(true), endpoint_override: Some(endpoint), reply_timeout,
            })
        }

        #[cfg(test)]
        pub(super) fn has_conn(&self) -> bool { self.conn.lock().unwrap_or_else(|e| e.into_inner()).active.is_some() }

        #[cfg(test)]
        pub(super) fn conn_slot(&self) -> &Arc<Mutex<ConnSlot>> { &self.conn }

        fn ensure_connected(&self) -> Result<(), SpeechError> {
            loop {
                let (live, dead, retired) = {
                    let mut guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
                    let (on_worker, retired) = (guard.on_worker(thread::current().id()), take_joinable(&mut guard));
                    if guard.active.as_ref().is_some_and(|c| !c.disconnected.load(Ordering::Acquire)) {
                        (true, None, retired)
                    } else {
                        let mut dead = guard.active.take();
                        if on_worker && let Some(d) = dead.as_mut() { retire_handles(d, &mut guard.retired); }
                        (false, dead, retired)
                    }
                };
                join_all(retired);
                if live { return Ok(()); }
                let Some(dead) = dead else { break };
                teardown_connection(dead);
            }

            let stream = self.open_transport()?;
            let reader_stream = stream
                .try_clone()
                .map_err(|e| SpeechError::Unavailable(format!("clone speechd stream: {e}")))?;
            let writer_stream = stream
                .try_clone()
                .map_err(|e| SpeechError::Unavailable(format!("clone speechd stream: {e}")))?;
            let reply_timeout = self.reply_timeout;
            writer_stream.set_write_timeout(Some(reply_timeout));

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

            let w_conn = self.conn.clone();
            let w_disc = disconnected.clone();
            let w_voices = self.voices.clone();
            let w_sink = self.sink.clone();
            let writer = thread::Builder::new()
                .name("rune-speech-ssip-write".into())
                .spawn(move || {
                    writer_loop(writer_stream, cmd_rx, reply_rx, pending_id, w_conn, w_disc, w_voices, w_sink, ready_tx, reply_timeout)
                })
                .map_err(|e| SpeechError::Unavailable(format!("spawn SSIP writer: {e}")))?;

            let new_conn = Connection {
                tx: cmd_tx,
                stream,
                shutting_down,
                disconnected,
                writer: Some(writer),
                reader: Some(reader),
            };
            // Slightly exceed `reply_timeout` so a single stalled init command surfaces its own error.
            match ready_rx.recv_timeout(reply_timeout.saturating_add(Duration::from_millis(100))) {
                Ok(Ok(())) => {
                    let (obsolete, retired) = {
                        let mut guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
                        let (on_worker, retired) = (guard.on_worker(thread::current().id()), take_joinable(&mut guard));
                        let mut obsolete = if guard.active.as_ref().is_some_and(|c| !c.disconnected.load(Ordering::Acquire)) {
                            Some(new_conn)
                        } else {
                            guard.active.replace(new_conn)
                        };
                        if on_worker && let Some(d) = obsolete.as_mut() { retire_handles(d, &mut guard.retired); }
                        (obsolete, retired)
                    };
                    join_all(retired);
                    if let Some(dead) = obsolete { teardown_connection(dead); }
                    self.voices_loaded.store(true, Ordering::Release);
                    Ok(())
                }
                Ok(Err(err)) => {
                    teardown_connection(new_conn);
                    Err(err)
                }
                Err(_) => {
                    teardown_connection(new_conn);
                    Err(SpeechError::Unavailable("speech-dispatcher handshake timed out".into()))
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

            if let Ok(t) = connect_endpoint(&endpoint) {
                return Ok(t);
            }

            // Single bounded `speech-dispatcher --spawn` fallback for Unix sockets.
            if matches!(endpoint, SsipEndpoint::Unix(_))
                && !self.spawn_attempted.swap(true, Ordering::AcqRel)
            {
                try_spawn_speechd();
                if let Ok(t) = connect_endpoint(&endpoint) {
                    return Ok(t);
                }
            }

            Err(SpeechError::Unavailable(
                "speech-dispatcher is not running or installed".into(),
            ))
        }

        fn send_cmd(&self, mut cmd: Cmd) -> Result<(), SpeechError> {
            for attempt in 0..2 {
                self.ensure_connected()?;
                match try_send_on_slot(&self.conn, cmd) {
                    Ok(()) => return Ok(()),
                    Err((_, msg)) if attempt == 1 => return Err(SpeechError::Unavailable(msg.into())),
                    Err((returned, _)) => cmd = returned,
                }
            }
            Err(SpeechError::Unavailable("speech-dispatcher disconnected".into()))
        }
    }

    impl SpeechBackend for LinuxBackend {
        fn is_available(&self) -> bool {
            self.ensure_connected().is_ok()
        }

        fn voices(&self) -> Arc<[SpeechVoice]> {
            let _ok = self.ensure_connected().is_ok();
            self.voices_loaded.store(true, Ordering::Release);
            self.voices.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }

        fn voices_loaded(&self) -> bool { self.voices_loaded.load(Ordering::Acquire) }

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
            if let Some(conn) = guard.active.as_ref() && !conn.disconnected.load(Ordering::Acquire) {
                let _ok = conn.tx.send(Cmd::Stop).is_ok();
            }
        }

        fn shutdown(&self) {
            // Enqueue `Cmd::Shutdown` and defer/drain `retired` under `self.conn` before unlocking.
            let (taken, retired) = {
                let mut guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
                let me = thread::current().id();
                let (on_worker, retired) = (guard.on_worker(me), take_joinable(&mut guard));
                let mut taken = guard.active.take().map(|conn| {
                    let on_writer = conn.writer.as_ref().is_some_and(|w| w.thread().id() == me);
                    conn.shutting_down.store(true, Ordering::Release);
                    let done_rx = (!conn.disconnected.load(Ordering::Acquire)).then(|| mpsc::sync_channel::<()>(1))
                        .and_then(|(tx, rx)| conn.tx.send(Cmd::Shutdown(tx)).ok().map(|()| rx));
                    (conn, done_rx, on_writer)
                });
                if on_worker && let Some((conn, _, _)) = taken.as_mut() { retire_handles(conn, &mut guard.retired); }
                (taken, retired)
            };
            if let Some((conn, done_rx, on_writer)) = taken {
                if let Some(done_rx) = done_rx && !on_writer { let _ok = done_rx.recv_timeout(SHUTDOWN_ACK_TIMEOUT).is_ok(); }
                teardown_connection(conn);
            }
            join_all(retired);
        }
    }

    fn connect_endpoint(ep: &SsipEndpoint) -> io::Result<Transport> {
        let (host, port) = match ep {
            SsipEndpoint::Unix(path) => return UnixStream::connect(path).map(Transport::Unix),
            SsipEndpoint::Tcp { host, port } => (host.as_str(), *port),
        };
        if let Ok(ip) = host.parse::<IpAddr>() {
            return TcpStream::connect_timeout(&SocketAddr::new(ip, port), CONNECT_TIMEOUT).map(Transport::Tcp);
        }
        let deadline = rune_core::time::now() + CONNECT_TIMEOUT;
        let mut last_err = None;
        for addr in (host, port).to_socket_addrs()? {
            let rem = deadline.saturating_duration_since(rune_core::time::now());
            if rem.is_zero() {
                return Err(last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "SSIP TCP connect timed out")));
            }
            match TcpStream::connect_timeout(&addr, rem) {
                Ok(stream) => return Ok(Transport::Tcp(stream)),
                Err(err) => last_err = Some(err),
            }
        }
        Err(last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::AddrNotAvailable, "SSIP TCP address resolved empty")))
    }

    fn try_spawn_speechd() {
        let Ok(mut child) = Command::new("speech-dispatcher")
            .arg("--spawn")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return;
        };
        if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
            return;
        }
        // `rune-speech` forbids `unsafe` on Linux (no `libc`/`pidfd_open`), so block a one-shot
        // reaper in `waitpid` instead of polling at 50 Hz; it also reaps past the budget.
        let (done_tx, done_rx) = mpsc::sync_channel::<()>(1);
        let shared = Arc::new(Mutex::new(Some(child)));
        let worker = Arc::clone(&shared);
        let spawned = thread::Builder::new().name("rune-speech-spawn-wait".into()).spawn(move || {
            let taken = worker.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(mut c) = taken { let _ok = c.wait().is_ok(); }
            let _ok = done_tx.send(()).is_ok();
        });
        if spawned.is_ok() {
            let _ok = done_rx.recv_timeout(SPAWN_WAIT_BUDGET).is_ok();
            return;
        }
        let taken = shared.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(mut c) = taken {
            let start = rune_core::time::now();
            while !matches!(c.try_wait(), Ok(Some(_)) | Err(_)) {
                let rem = SPAWN_WAIT_BUDGET.saturating_sub(start.elapsed());
                if rem.is_zero() { break; }
                thread::sleep(rem.min(Duration::from_millis(10)));
            }
        }
    }

    fn reader_loop(
        stream: Transport,
        reply_tx: mpsc::Sender<SsipReply>,
        msg_map: Arc<Mutex<HashMap<u64, UtteranceId>>>,
        pending_id: Arc<Mutex<Option<UtteranceId>>>,
        shutting_down: Arc<AtomicBool>,
        disconnected: Arc<AtomicBool>,
        sink: SpeechSink,
    ) {
        let mut reader = BufReader::new(stream);
        let mut parser = SsipParser::new();
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let Some(msg) = parser.feed_line(&line) else {
                continue;
            };
            match msg {
                SsipMessage::Reply(reply) => {
                    // Bind `225-<msg_id>` to the pending utterance BEFORE reading any subsequent
                    // async `701 BEGIN` / `700 INDEX MARK` / `702 END` lines from the same read.
                    if reply.code == 225 {
                        if let Some(msg_id) =
                            reply.lines.first().and_then(|s| s.trim().parse::<u64>().ok())
                        {
                            if let Some(id) =
                                pending_id.lock().unwrap_or_else(|e| e.into_inner()).take()
                            {
                                msg_map.lock().unwrap_or_else(|e| e.into_inner()).insert(msg_id, id);
                            }
                        }
                    }
                    if reply_tx.send(reply).is_err() {
                        break;
                    }
                }
                SsipMessage::Event(ev) => dispatch_event(ev, &msg_map, &sink),
            }
        }

        disconnected.store(true, Ordering::Release);
        if !shutting_down.load(Ordering::Acquire) {
            let mut abandoned: Vec<UtteranceId> =
                msg_map.lock().unwrap_or_else(|e| e.into_inner()).drain().map(|(_, id)| id).collect();
            if let Some(pending) = pending_id.lock().unwrap_or_else(|e| e.into_inner()).take() {
                if !abandoned.contains(&pending) {
                    abandoned.push(pending);
                }
            }
            for id in abandoned {
                sink.on_failed(
                    id,
                    SpeechError::Unavailable("speech-dispatcher connection closed unexpectedly".into()),
                );
            }
        }
    }

    fn dispatch_event(
        ev: SsipEvent,
        msg_map: &Mutex<HashMap<u64, UtteranceId>>,
        sink: &SpeechSink,
    ) {
        match ev {
            SsipEvent::Begin { msg_id } => {
                let id = msg_map.lock().unwrap_or_else(|e| e.into_inner()).get(&msg_id).copied();
                if let Some(id) = id {
                    sink.on_started(id);
                }
            }
            SsipEvent::IndexMark { msg_id, mark } => {
                let id = msg_map.lock().unwrap_or_else(|e| e.into_inner()).get(&msg_id).copied();
                if let (Some(id), Some(range)) = (id, parse_word_mark(&mark)) {
                    sink.on_word(id, range);
                }
            }
            SsipEvent::Pause { msg_id } => {
                let id = msg_map.lock().unwrap_or_else(|e| e.into_inner()).get(&msg_id).copied();
                if let Some(id) = id {
                    sink.on_paused(id);
                }
            }
            SsipEvent::Resume { msg_id } => {
                let id = msg_map.lock().unwrap_or_else(|e| e.into_inner()).get(&msg_id).copied();
                if let Some(id) = id {
                    sink.on_resumed(id);
                }
            }
            SsipEvent::End { msg_id } => {
                let id = msg_map.lock().unwrap_or_else(|e| e.into_inner()).remove(&msg_id);
                if let Some(id) = id {
                    sink.on_finished(id);
                }
            }
            SsipEvent::Cancel { msg_id } => {
                let id = msg_map.lock().unwrap_or_else(|e| e.into_inner()).remove(&msg_id);
                if let Some(id) = id {
                    sink.on_cancelled(id);
                }
            }
        }
    }

    enum SsipError { Transport(SpeechError), Rejected(SpeechError) }

    impl SsipError {
        fn into_speech_error(self) -> SpeechError {
            match self { Self::Transport(err) | Self::Rejected(err) => err }
        }
    }

    fn recv_reply(reply_rx: &mpsc::Receiver<SsipReply>, timeout: Duration, label: &str) -> Result<SsipReply, SsipError> {
        reply_rx.recv_timeout(timeout).map_err(|err| {
            let suffix = match err {
                mpsc::RecvTimeoutError::Timeout => "timed out",
                mpsc::RecvTimeoutError::Disconnected => "reader disconnected",
            };
            SsipError::Transport(SpeechError::Backend(format!("{label}: {suffix}")))
        })
    }

    fn send_line(stream: &mut Transport, reply_rx: &mpsc::Receiver<SsipReply>, timeout: Duration, cmd: &str) -> Result<SsipReply, SsipError> {
        stream
            .write_all(cmd.as_bytes())
            .and_then(|()| stream.write_all(b"\r\n"))
            .and_then(|()| stream.flush())
            .map_err(|e| SsipError::Transport(SpeechError::Backend(format!("SSIP write failed: {e}"))))?;
        recv_reply(reply_rx, timeout, "SSIP reply")
    }

    struct VoiceDefaults {
        voice: Option<String>,
        language: Option<String>,
        overridden: bool,
    }

    fn writer_loop(
        mut stream: Transport,
        cmd_rx: mpsc::Receiver<Cmd>,
        reply_rx: mpsc::Receiver<SsipReply>,
        pending_id: Arc<Mutex<Option<UtteranceId>>>,
        conn_slot: Arc<Mutex<ConnSlot>>,
        disconnected: Arc<AtomicBool>,
        voices: Arc<Mutex<Arc<[SpeechVoice]>>>,
        sink: SpeechSink,
        ready_tx: mpsc::SyncSender<Result<(), SpeechError>>,
        reply_timeout: Duration,
    ) {
        let mut defaults = VoiceDefaults { voice: None, language: None, overridden: false };
        let init_res = (|| -> Result<bool, SpeechError> {
            let send = |s: &mut Transport, cmd: &str| {
                send_line(s, &reply_rx, reply_timeout, cmd).map_err(SsipError::into_speech_error)
            };
            let r1 = send(&mut stream, "SET SELF CLIENT_NAME rune:speech:main")?;
            if !r1.is_ok() {
                return Err(SpeechError::Unavailable(format!("SSIP CLIENT_NAME failed: {}", r1.message)));
            }
            let r_notif = send(&mut stream, "SET SELF NOTIFICATION ALL ON")?;
            if !r_notif.is_ok() {
                return Err(SpeechError::Unavailable(format!("SSIP NOTIFICATION ALL ON rejected: {}", r_notif.message)));
            }
            let ssml_enabled = send(&mut stream, "SET SELF SSML_MODE ON")?.is_ok();
            let vr = send(&mut stream, "LIST SYNTHESIS_VOICES")?;
            if vr.is_ok() {
                let parsed = parse_voice_list(&vr.lines);
                if let Some(first) = parsed.first() {
                    defaults.voice = (!first.id.is_empty()).then(|| first.id.clone());
                    defaults.language =
                        (!first.language.is_empty()).then(|| first.language.clone());
                }
                *voices.lock().unwrap_or_else(|e| e.into_inner()) = Arc::from(parsed);
            }
            Ok(ssml_enabled)
        })();

        let ssml_enabled = match init_res {
            Ok(enabled) => {
                let _ok = ready_tx.send(Ok(())).is_ok();
                enabled
            }
            Err(err) => {
                disconnected.store(true, Ordering::Release);
                stream.shutdown_both();
                let _ok = ready_tx.send(Err(err)).is_ok();
                return;
            }
        };

        let drain_buffered = || {
            while let Ok(queued) = cmd_rx.try_recv() {
                match queued {
                    Cmd::Speak { id, .. } => sink.on_failed(id, SpeechError::Unavailable("speech-dispatcher connection reset after timeout".into())),
                    Cmd::Shutdown(done_tx) => { let _ok = done_tx.send(()).is_ok(); }
                    Cmd::Pause | Cmd::Resume | Cmd::Stop | Cmd::RefreshVoices => {}
                }
            }
        };
        let disconnect = |s: &Transport| {
            // Shut down the socket before detaching so `reader_loop` wakes even if preempted
            // before `shutdown()` joins the retired handles; detach before drain for TOCTOU.
            disconnected.store(true, Ordering::Release);
            s.shutdown_both();
            drop(detach_conn(&conn_slot, &disconnected));
        };
        let reset_conn = |s: &Transport| { disconnect(s); drain_buffered(); };

        while let Ok(cmd) = cmd_rx.recv() {
            match cmd {
                Cmd::Speak { id, text, options } => {
                    let mut pending_armed = false;
                    let res = exec_speak(&mut stream, &reply_rx, reply_timeout, &pending_id, &mut pending_armed, &mut defaults, ssml_enabled, id, &text, &options);
                    if let Err(err) = res {
                        let still_pending = pending_id.lock().unwrap_or_else(|e| e.into_inner()).take() == Some(id);
                        let report = !pending_armed || still_pending;
                        match err {
                            SsipError::Transport(speech_err) => {
                                disconnect(&stream);
                                if report { sink.on_failed(id, speech_err); }
                                drain_buffered();
                                break;
                            }
                            SsipError::Rejected(speech_err) => {
                                if report { sink.on_failed(id, speech_err); }
                            }
                        }
                    }
                }
                Cmd::Pause | Cmd::Resume | Cmd::Stop => {
                    let line = match cmd {
                        Cmd::Pause => "PAUSE SELF",
                        Cmd::Resume => "RESUME SELF",
                        _ => "CANCEL SELF",
                    };
                    if send_line(&mut stream, &reply_rx, reply_timeout, line).is_err() {
                        reset_conn(&stream);
                        break;
                    }
                }
                Cmd::RefreshVoices => match send_line(&mut stream, &reply_rx, reply_timeout, "LIST SYNTHESIS_VOICES") {
                    Ok(vr) if vr.is_ok() => {
                        *voices.lock().unwrap_or_else(|e| e.into_inner()) = Arc::from(parse_voice_list(&vr.lines));
                        sink.on_voices_changed();
                    }
                    Ok(_) => {}
                    Err(_) => { reset_conn(&stream); break; }
                }
                Cmd::Shutdown(done_tx) => {
                    if send_line(&mut stream, &reply_rx, reply_timeout, "CANCEL SELF").is_ok() {
                        let _ok = send_line(&mut stream, &reply_rx, reply_timeout, "QUIT").is_ok();
                    }
                    let _ok = stream.flush().is_ok();
                    let _ok = done_tx.send(()).is_ok();
                    break;
                }
            }
        }
    }

    fn exec_speak(
        stream: &mut Transport,
        reply_rx: &mpsc::Receiver<SsipReply>,
        timeout: Duration,
        pending_id: &Mutex<Option<UtteranceId>>,
        pending_armed: &mut bool,
        defaults: &mut VoiceDefaults,
        ssml_enabled: bool,
        id: UtteranceId,
        text: &str,
        options: &SpeechOptions,
    ) -> Result<(), SsipError> {
        let send = |s: &mut Transport, cmd: &str| send_line(s, reply_rx, timeout, cmd);
        let _reply = send(stream, &format!("SET SELF RATE {}", map_rate(options.rate_value())))?;
        let _reply = send(stream, &format!("SET SELF PITCH {}", map_pitch(options.pitch_value())))?;
        let _reply = send(stream, &format!("SET SELF VOLUME {}", map_volume(options.volume_value())))?;
        if let Some(voice) = options.voice_id() {
            let clean = sanitize_command_arg(voice);
            if !clean.is_empty() && send(stream, &format!("SET SELF SYNTHESIS_VOICE {clean}"))?.is_ok() {
                defaults.overridden = true;
            }
        } else if let Some(lang) = options.language_tag() {
            let clean = sanitize_command_arg(lang);
            if !clean.is_empty() && send(stream, &format!("SET SELF LANGUAGE {clean}"))?.is_ok() {
                defaults.overridden = true;
            }
        } else if defaults.overridden {
            if let Some(ref lang) = defaults.language {
                let clean = sanitize_command_arg(lang);
                if !clean.is_empty() {
                    let _reply = send(stream, &format!("SET SELF LANGUAGE {clean}"))?;
                }
            }
            if let Some(ref voice) = defaults.voice {
                let clean = sanitize_command_arg(voice);
                if !clean.is_empty() {
                    let _reply = send(stream, &format!("SET SELF SYNTHESIS_VOICE {clean}"))?;
                }
            } else {
                let _reply = send(stream, "SET SELF VOICE MALE1")?;
            }
            defaults.overridden = false;
        }

        let r_start = send_line(stream, reply_rx, timeout, "SPEAK")?;
        if !r_start.is_ok() {
            return Err(SsipError::Rejected(SpeechError::Backend(format!(
                "SSIP SPEAK rejected: {}",
                r_start.message
            ))));
        }

        *pending_id.lock().unwrap_or_else(|e| e.into_inner()) = Some(id);
        *pending_armed = true;

        let stuffed = if ssml_enabled {
            dot_stuff_payload(&build_ssml_with_marks(text))
        } else {
            dot_stuff_payload(text)
        };
        stream
            .write_all(stuffed.as_bytes())
            .and_then(|()| stream.flush())
            .map_err(|e| {
                SsipError::Transport(SpeechError::Backend(format!("SSIP data write failed: {e}")))
            })?;

        let r_queued = recv_reply(reply_rx, timeout, "SSIP SPEAK queue reply")?;
        if !r_queued.is_ok() {
            return Err(SsipError::Rejected(SpeechError::Backend(format!(
                "SSIP SPEAK failed: {}",
                r_queued.message
            ))));
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
pub(crate) use client::LinuxBackend;