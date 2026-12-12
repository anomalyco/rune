//! Pure-Rust Linux SSIP (`speech-dispatcher`) text-to-speech backend.

#![forbid(unsafe_code)]

pub(crate) mod ssip;
#[cfg(test)]
mod ssip_tests;

#[cfg(target_os = "linux")]
mod client {
    use std::collections::HashMap;
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::net::{Shutdown, TcpStream};
    use std::os::unix::net::UnixStream;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    use crate::machine::{SpeechBackend, SpeechSink};
    use crate::model::{SpeechError, SpeechOptions, SpeechVoice, UtteranceId};

    use super::ssip::{
        SsipEndpoint, SsipEvent, SsipMessage, SsipParser, SsipReply, build_ssml_with_marks,
        dot_stuff_payload, map_pitch, map_rate, map_volume, parse_voice_list, parse_word_mark,
        resolve_endpoint, sanitize_command_arg,
    };

    const REPLY_TIMEOUT: Duration = Duration::from_secs(2);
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

        fn shutdown_both(&self) {
            match self {
                Self::Unix(s) => {
                    let _ok = s.shutdown(Shutdown::Both).is_ok();
                }
                Self::Tcp(s) => {
                    let _ok = s.shutdown(Shutdown::Both).is_ok();
                }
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

    enum Cmd {
        Speak { id: UtteranceId, text: String, options: SpeechOptions },
        Pause,
        Resume,
        Stop,
        RefreshVoices,
        Shutdown,
    }

    struct Connection {
        tx: mpsc::Sender<Cmd>,
        stream: Transport,
        writer: Option<JoinHandle<()>>,
        reader: Option<JoinHandle<()>>,
    }

    pub(crate) struct LinuxBackend {
        sink: SpeechSink,
        voices: Arc<Mutex<Arc<[SpeechVoice]>>>,
        conn: Mutex<Option<Connection>>,
        spawn_attempted: AtomicBool,
        endpoint_override: Option<SsipEndpoint>,
    }

    impl LinuxBackend {
        pub(crate) fn new(sink: SpeechSink) -> Arc<dyn SpeechBackend> {
            Arc::new(Self {
                sink,
                voices: Arc::new(Mutex::new(Arc::from([]))),
                conn: Mutex::new(None),
                spawn_attempted: AtomicBool::new(false),
                endpoint_override: None,
            })
        }

        #[cfg(test)]
        pub(crate) fn with_endpoint(
            endpoint: SsipEndpoint,
            sink: SpeechSink,
        ) -> Arc<dyn SpeechBackend> {
            Arc::new(Self {
                sink,
                voices: Arc::new(Mutex::new(Arc::from([]))),
                conn: Mutex::new(None),
                spawn_attempted: AtomicBool::new(true),
                endpoint_override: Some(endpoint),
            })
        }

        fn ensure_connected(&self) -> Result<(), SpeechError> {
            let mut guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_some() {
                return Ok(());
            }
            let stream = self.open_transport()?;
            let reader_stream = stream
                .try_clone()
                .map_err(|e| SpeechError::Unavailable(format!("clone speechd stream: {e}")))?;
            let writer_stream = stream
                .try_clone()
                .map_err(|e| SpeechError::Unavailable(format!("clone speechd stream: {e}")))?;

            let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
            let (reply_tx, reply_rx) = mpsc::channel::<SsipReply>();
            let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), SpeechError>>(1);
            let msg_map = Arc::new(Mutex::new(HashMap::<u64, UtteranceId>::new()));
            let pending_id = Arc::new(Mutex::new(None::<UtteranceId>));

            let r_map = msg_map.clone();
            let r_pending = pending_id.clone();
            let r_sink = self.sink.clone();
            let reader = thread::Builder::new()
                .name("rune-speech-ssip-read".into())
                .spawn(move || reader_loop(reader_stream, reply_tx, r_map, r_pending, r_sink))
                .map_err(|e| SpeechError::Unavailable(format!("spawn SSIP reader: {e}")))?;

            let w_voices = self.voices.clone();
            let w_sink = self.sink.clone();
            let writer = thread::Builder::new()
                .name("rune-speech-ssip-write".into())
                .spawn(move || {
                    writer_loop(
                        writer_stream,
                        cmd_rx,
                        reply_rx,
                        pending_id,
                        w_voices,
                        w_sink,
                        ready_tx,
                    )
                })
                .map_err(|e| SpeechError::Unavailable(format!("spawn SSIP writer: {e}")))?;

            match ready_rx.recv_timeout(REPLY_TIMEOUT) {
                Ok(Ok(())) => {
                    *guard = Some(Connection {
                        tx: cmd_tx,
                        stream,
                        writer: Some(writer),
                        reader: Some(reader),
                    });
                    Ok(())
                }
                Ok(Err(err)) => {
                    stream.shutdown_both();
                    let _w = writer.join().is_ok();
                    let _r = reader.join().is_ok();
                    Err(err)
                }
                Err(_) => {
                    stream.shutdown_both();
                    let _w = writer.join().is_ok();
                    let _r = reader.join().is_ok();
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

        fn send_cmd(&self, cmd: Cmd) -> Result<(), SpeechError> {
            self.ensure_connected()?;
            let guard = self.conn.lock().unwrap_or_else(|e| e.into_inner());
            let Some(conn) = guard.as_ref() else {
                return Err(SpeechError::Unavailable("speech-dispatcher disconnected".into()));
            };
            conn.tx
                .send(cmd)
                .map_err(|_| SpeechError::Unavailable("speech-dispatcher worker stopped".into()))
        }
    }

    impl SpeechBackend for LinuxBackend {
        fn is_available(&self) -> bool {
            self.ensure_connected().is_ok()
        }

        fn voices(&self) -> Arc<[SpeechVoice]> {
            let _ok = self.ensure_connected().is_ok();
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
            if let Some(conn) = guard.as_ref() {
                let _ok = conn.tx.send(Cmd::Stop).is_ok();
            }
        }

        fn shutdown(&self) {
            let taken = self.conn.lock().unwrap_or_else(|e| e.into_inner()).take();
            let Some(mut conn) = taken else {
                return;
            };
            let _ok = conn.tx.send(Cmd::Shutdown).is_ok();
            conn.stream.shutdown_both();
            if let Some(w) = conn.writer.take() {
                let _ok = w.join().is_ok();
            }
            if let Some(r) = conn.reader.take() {
                let _ok = r.join().is_ok();
            }
        }
    }

    fn connect_endpoint(ep: &SsipEndpoint) -> io::Result<Transport> {
        match ep {
            SsipEndpoint::Unix(path) => UnixStream::connect(path).map(Transport::Unix),
            SsipEndpoint::Tcp { host, port } => TcpStream::connect((host.as_str(), *port))
                .map(Transport::Tcp),
        }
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
        let start = rune_core::time::now();
        while start.elapsed() < SPAWN_WAIT_BUDGET {
            if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn reader_loop(
        stream: Transport,
        reply_tx: mpsc::Sender<SsipReply>,
        msg_map: Arc<Mutex<HashMap<u64, UtteranceId>>>,
        pending_id: Arc<Mutex<Option<UtteranceId>>>,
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

    fn send_line(
        stream: &mut Transport,
        reply_rx: &mpsc::Receiver<SsipReply>,
        cmd: &str,
    ) -> Result<SsipReply, SpeechError> {
        stream
            .write_all(cmd.as_bytes())
            .and_then(|()| stream.write_all(b"\r\n"))
            .and_then(|()| stream.flush())
            .map_err(|e| SpeechError::Backend(format!("SSIP write failed: {e}")))?;
        reply_rx
            .recv_timeout(REPLY_TIMEOUT)
            .map_err(|_| SpeechError::Backend("SSIP reply timed out".into()))
    }

    fn writer_loop(
        mut stream: Transport,
        cmd_rx: mpsc::Receiver<Cmd>,
        reply_rx: mpsc::Receiver<SsipReply>,
        pending_id: Arc<Mutex<Option<UtteranceId>>>,
        voices: Arc<Mutex<Arc<[SpeechVoice]>>>,
        sink: SpeechSink,
        ready_tx: mpsc::SyncSender<Result<(), SpeechError>>,
    ) {
        let init_res = (|| -> Result<(), SpeechError> {
            let r1 = send_line(&mut stream, &reply_rx, "SET SELF CLIENT_NAME rune:speech:main")?;
            if !r1.is_ok() {
                return Err(SpeechError::Unavailable(format!(
                    "SSIP CLIENT_NAME failed: {}",
                    r1.message
                )));
            }
            let _ok = send_line(&mut stream, &reply_rx, "SET SELF NOTIFICATION ALL ON");
            let _ok = send_line(&mut stream, &reply_rx, "SET SELF SSML_MODE ON");
            if let Ok(vr) = send_line(&mut stream, &reply_rx, "LIST SYNTHESIS_VOICES") {
                if vr.is_ok() {
                    *voices.lock().unwrap_or_else(|e| e.into_inner()) =
                        Arc::from(parse_voice_list(&vr.lines));
                }
            }
            Ok(())
        })();

        let ok = init_res.is_ok();
        let _ok = ready_tx.send(init_res).is_ok();
        if !ok {
            return;
        }

        while let Ok(cmd) = cmd_rx.recv() {
            match cmd {
                Cmd::Speak { id, text, options } => {
                    if let Err(err) =
                        exec_speak(&mut stream, &reply_rx, &pending_id, id, &text, &options)
                    {
                        *pending_id.lock().unwrap_or_else(|e| e.into_inner()) = None;
                        sink.on_failed(id, err);
                    }
                }
                Cmd::Pause => {
                    let _ok = send_line(&mut stream, &reply_rx, "PAUSE SELF");
                }
                Cmd::Resume => {
                    let _ok = send_line(&mut stream, &reply_rx, "RESUME SELF");
                }
                Cmd::Stop => {
                    let _ok = send_line(&mut stream, &reply_rx, "CANCEL SELF");
                }
                Cmd::RefreshVoices => {
                    if let Ok(vr) = send_line(&mut stream, &reply_rx, "LIST SYNTHESIS_VOICES") {
                        if vr.is_ok() {
                            *voices.lock().unwrap_or_else(|e| e.into_inner()) =
                                Arc::from(parse_voice_list(&vr.lines));
                            sink.on_voices_changed();
                        }
                    }
                }
                Cmd::Shutdown => {
                    let _ok = send_line(&mut stream, &reply_rx, "CANCEL SELF");
                    let _ok = send_line(&mut stream, &reply_rx, "QUIT");
                    break;
                }
            }
        }
    }

    fn exec_speak(
        stream: &mut Transport,
        reply_rx: &mpsc::Receiver<SsipReply>,
        pending_id: &Mutex<Option<UtteranceId>>,
        id: UtteranceId,
        text: &str,
        options: &SpeechOptions,
    ) -> Result<(), SpeechError> {
        let rate = map_rate(options.rate_value());
        let pitch = map_pitch(options.pitch_value());
        let volume = map_volume(options.volume_value());
        let _ok = send_line(stream, reply_rx, &format!("SET SELF RATE {rate}"));
        let _ok = send_line(stream, reply_rx, &format!("SET SELF PITCH {pitch}"));
        let _ok = send_line(stream, reply_rx, &format!("SET SELF VOLUME {volume}"));
        if let Some(voice) = options.voice_id() {
            let clean = sanitize_command_arg(voice);
            if !clean.is_empty() {
                let _ok = send_line(stream, reply_rx, &format!("SET SELF SYNTHESIS_VOICE {clean}"));
            }
        } else if let Some(lang) = options.language_tag() {
            let clean = sanitize_command_arg(lang);
            if !clean.is_empty() {
                let _ok = send_line(stream, reply_rx, &format!("SET SELF LANGUAGE {clean}"));
            }
        }

        let r_start = send_line(stream, reply_rx, "SPEAK")?;
        if !r_start.is_ok() {
            return Err(SpeechError::Backend(format!(
                "SSIP SPEAK rejected: {}",
                r_start.message
            )));
        }

        *pending_id.lock().unwrap_or_else(|e| e.into_inner()) = Some(id);

        let ssml = build_ssml_with_marks(text);
        let stuffed = dot_stuff_payload(&ssml);
        stream
            .write_all(stuffed.as_bytes())
            .and_then(|()| stream.flush())
            .map_err(|e| SpeechError::Backend(format!("SSIP data write failed: {e}")))?;

        let r_queued = reply_rx
            .recv_timeout(REPLY_TIMEOUT)
            .map_err(|_| SpeechError::Backend("SSIP SPEAK queue reply timed out".into()))?;
        if !r_queued.is_ok() {
            return Err(SpeechError::Backend(format!(
                "SSIP SPEAK failed: {}",
                r_queued.message
            )));
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
pub(crate) use client::LinuxBackend;