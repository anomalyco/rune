//! Linux SSIP stream transport, connection helpers, and reader/writer worker loops.

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use crate::machine::SpeechSink;
use crate::model::{SpeechError, SpeechOptions, SpeechVoice, UtteranceId};

use super::SHUTDOWN_ACK_TIMEOUT;
use super::ssip::{
    SsipEndpoint, SsipEvent, SsipMessage, SsipParser, SsipReply, build_ssml_with_marks,
    dot_stuff_payload, map_pitch, map_rate, map_volume, parse_voice_list, parse_word_mark,
    sanitize_command_arg,
};

const SPAWN_WAIT_BUDGET: Duration = Duration::from_millis(500);

pub(super) enum Transport {
    Unix(UnixStream),
    Tcp(TcpStream),
}

impl Transport {
    pub(super) fn try_clone(&self) -> io::Result<Self> {
        match self {
            Self::Unix(s) => s.try_clone().map(Self::Unix),
            Self::Tcp(s) => s.try_clone().map(Self::Tcp),
        }
    }

    pub(super) fn set_write_timeout(&self, dur: Option<Duration>) {
        match self {
            Self::Unix(s) => {
                let _ok = s.set_write_timeout(dur).is_ok();
            }
            Self::Tcp(s) => {
                let _ok = s.set_write_timeout(dur).is_ok();
            }
        }
    }

    pub(super) fn shutdown_both(&self) {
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

pub(super) enum Cmd {
    Speak { id: UtteranceId, text: String, options: SpeechOptions },
    Pause,
    Resume,
    Stop,
    RefreshVoices,
    Shutdown(mpsc::SyncSender<()>),
}

pub(super) fn connect_endpoint(ep: &SsipEndpoint, timeout: Duration) -> io::Result<Transport> {
    match ep {
        SsipEndpoint::Unix(path) => UnixStream::connect(path).map(Transport::Unix),
        SsipEndpoint::Tcp { host, port } => {
            let deadline = rune_core::time::now() + timeout;
            let addrs = (host.as_str(), *port).to_socket_addrs()?;
            let mut last_err: Option<io::Error> = None;
            for addr in addrs {
                let rem = deadline.saturating_duration_since(rune_core::time::now());
                if rem.is_zero() {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "SSIP TCP connect timed out",
                    ));
                }
                match TcpStream::connect_timeout(&addr, rem) {
                    Ok(stream) => {
                        let _ok = stream.set_nodelay(true).is_ok();
                        return Ok(Transport::Tcp(stream));
                    }
                    Err(err) => {
                        last_err = Some(err);
                    }
                }
            }
            Err(last_err.unwrap_or_else(|| {
                io::Error::new(io::ErrorKind::AddrNotAvailable, "no socket addresses resolved")
            }))
        }
    }
}

pub(super) fn try_spawn_speechd() {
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

pub(super) fn reader_loop(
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

    // Drop `reply_tx` before invoking callbacks so `writer_loop` wakes immediately from any
    // pending `reply_rx.recv_timeout` if a callback re-enters `ensure_connected` and joins it.
    drop(reply_tx);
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

fn send_line(
    stream: &mut Transport,
    reply_rx: &mpsc::Receiver<SsipReply>,
    cmd: &str,
    timeout: Duration,
) -> Result<SsipReply, SpeechError> {
    stream
        .write_all(cmd.as_bytes())
        .and_then(|()| stream.write_all(b"\r\n"))
        .and_then(|()| stream.flush())
        .map_err(|e| SpeechError::Backend(format!("SSIP write failed: {e}")))?;
    reply_rx.recv_timeout(timeout).map_err(|e| match e {
        mpsc::RecvTimeoutError::Timeout => SpeechError::Backend("SSIP reply timed out".into()),
        mpsc::RecvTimeoutError::Disconnected => {
            SpeechError::Unavailable("speech-dispatcher connection closed".into())
        }
    })
}

struct VoiceDefaults {
    voice: Option<String>,
    language: Option<String>,
    overridden: bool,
}

enum SpeakError {
    /// Server returned a non-2xx SSIP reply; stream framing remains synchronized.
    Protocol(SpeechError),
    /// Transport I/O error or reply timeout; stream framing may be desynchronized.
    Desync(SpeechError),
}

#[allow(clippy::too_many_arguments)]
pub(super) fn writer_loop(
    mut stream: Transport,
    cmd_rx: mpsc::Receiver<Cmd>,
    reply_rx: mpsc::Receiver<SsipReply>,
    pending_id: Arc<Mutex<Option<UtteranceId>>>,
    voices: Arc<Mutex<Arc<[SpeechVoice]>>>,
    disconnected: Arc<AtomicBool>,
    sink: SpeechSink,
    ready_tx: mpsc::SyncSender<Result<(), SpeechError>>,
    reply_timeout: Duration,
) {
    let mut defaults = VoiceDefaults { voice: None, language: None, overridden: false };
    let mut ssml_enabled = false;
    let init_deadline = rune_core::time::now() + reply_timeout;
    let init_res = (|| -> Result<(), SpeechError> {
        let rem = || -> Result<Duration, SpeechError> {
            let d = init_deadline.saturating_duration_since(rune_core::time::now());
            if d.is_zero() {
                Err(SpeechError::Unavailable("speech-dispatcher handshake timed out".into()))
            } else {
                Ok(d)
            }
        };
        let r1 =
            send_line(&mut stream, &reply_rx, "SET SELF CLIENT_NAME rune:speech:main", rem()?)?;
        if !r1.is_ok() {
            return Err(SpeechError::Unavailable(format!(
                "SSIP CLIENT_NAME failed: {}",
                r1.message
            )));
        }
        let r_notif =
            send_line(&mut stream, &reply_rx, "SET SELF NOTIFICATION ALL ON", rem()?)?;
        if !r_notif.is_ok() {
            return Err(SpeechError::Unavailable(format!(
                "SSIP NOTIFICATION ALL ON rejected: {}",
                r_notif.message
            )));
        }
        let r_ssml = send_line(&mut stream, &reply_rx, "SET SELF SSML_MODE ON", rem()?)?;
        ssml_enabled = r_ssml.is_ok();
        let vr = send_line(&mut stream, &reply_rx, "LIST SYNTHESIS_VOICES", rem()?)?;
        if vr.is_ok() {
            let parsed = parse_voice_list(&vr.lines);
            if let Some(first) = parsed.first() {
                defaults.voice = (!first.id.is_empty()).then(|| first.id.clone());
                defaults.language = (!first.language.is_empty()).then(|| first.language.clone());
            }
            *voices.lock().unwrap_or_else(|e| e.into_inner()) = Arc::from(parsed);
        }
        Ok(())
    })();

    let ok = init_res.is_ok();
    let _ok = ready_tx.send(init_res).is_ok();
    if !ok {
        disconnected.store(true, Ordering::Release);
        stream.shutdown_both();
        return;
    }

    let mut abort_err: Option<(Option<UtteranceId>, SpeechError)> = None;

    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            Cmd::Speak { id, text, options } => {
                let res = exec_speak(
                    &mut stream,
                    &reply_rx,
                    &pending_id,
                    &mut defaults,
                    ssml_enabled,
                    reply_timeout,
                    id,
                    &text,
                    &options,
                );
                *pending_id.lock().unwrap_or_else(|e| e.into_inner()) = None;
                match res {
                    Ok(()) => {}
                    Err(SpeakError::Protocol(err)) => {
                        sink.on_failed(id, err);
                    }
                    Err(SpeakError::Desync(err)) => {
                        abort_err = Some((Some(id), err));
                        break;
                    }
                }
            }
            Cmd::Pause => {
                if let Err(err) = send_line(&mut stream, &reply_rx, "PAUSE SELF", reply_timeout) {
                    abort_err = Some((None, err));
                    break;
                }
            }
            Cmd::Resume => {
                if let Err(err) = send_line(&mut stream, &reply_rx, "RESUME SELF", reply_timeout) {
                    abort_err = Some((None, err));
                    break;
                }
            }
            Cmd::Stop => {
                if let Err(err) = send_line(&mut stream, &reply_rx, "CANCEL SELF", reply_timeout) {
                    abort_err = Some((None, err));
                    break;
                }
            }
            Cmd::RefreshVoices => {
                match send_line(&mut stream, &reply_rx, "LIST SYNTHESIS_VOICES", reply_timeout) {
                    Ok(vr) => {
                        if vr.is_ok() {
                            *voices.lock().unwrap_or_else(|e| e.into_inner()) =
                                Arc::from(parse_voice_list(&vr.lines));
                            sink.on_voices_changed();
                        }
                    }
                    Err(err) => {
                        abort_err = Some((None, err));
                        break;
                    }
                }
            }
            Cmd::Shutdown(done_tx) => {
                let timeout = reply_timeout.min(SHUTDOWN_ACK_TIMEOUT);
                if send_line(&mut stream, &reply_rx, "CANCEL SELF", timeout).is_ok() {
                    let _ok = send_line(&mut stream, &reply_rx, "QUIT", timeout);
                }
                let _ok = stream.flush().is_ok();
                let _ok = done_tx.send(()).is_ok();
                break;
            }
        }
    }

    if let Some((failed_id, err)) = abort_err {
        // Tear down the desynced transport BEFORE invoking callbacks so re-entrant
        // queue advancement reconnects on a fresh stream instead of reusing this one.
        disconnected.store(true, Ordering::Release);
        stream.shutdown_both();

        if let Some(id) = failed_id {
            sink.on_failed(id, err.clone());
        }

        // Keep draining `cmd_rx` until `teardown_connection`/`shutdown` drops `tx` so a
        // concurrent `send_cmd` racing with `disconnected` never silently drops a `Cmd::Speak`
        // or leaves `Cmd::Shutdown` waiting for an acknowledgement.
        while let Ok(pending_cmd) = cmd_rx.recv() {
            match pending_cmd {
                Cmd::Speak { id, .. } => sink.on_failed(id, err.clone()),
                Cmd::Shutdown(done_tx) => {
                    let _ok = done_tx.send(()).is_ok();
                }
                Cmd::Pause | Cmd::Resume | Cmd::Stop | Cmd::RefreshVoices => {}
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn exec_speak(
    stream: &mut Transport,
    reply_rx: &mpsc::Receiver<SsipReply>,
    pending_id: &Mutex<Option<UtteranceId>>,
    defaults: &mut VoiceDefaults,
    ssml_enabled: bool,
    reply_timeout: Duration,
    id: UtteranceId,
    text: &str,
    options: &SpeechOptions,
) -> Result<(), SpeakError> {
    let rate = map_rate(options.rate_value());
    let pitch = map_pitch(options.pitch_value());
    let volume = map_volume(options.volume_value());
    send_line(stream, reply_rx, &format!("SET SELF RATE {rate}"), reply_timeout)
        .map_err(SpeakError::Desync)?;
    send_line(stream, reply_rx, &format!("SET SELF PITCH {pitch}"), reply_timeout)
        .map_err(SpeakError::Desync)?;
    send_line(stream, reply_rx, &format!("SET SELF VOLUME {volume}"), reply_timeout)
        .map_err(SpeakError::Desync)?;
    if let Some(voice) = options.voice_id() {
        let clean = sanitize_command_arg(voice);
        if !clean.is_empty() {
            send_line(
                stream,
                reply_rx,
                &format!("SET SELF SYNTHESIS_VOICE {clean}"),
                reply_timeout,
            )
            .map_err(SpeakError::Desync)?;
            defaults.overridden = true;
        }
    } else if let Some(lang) = options.language_tag() {
        let clean = sanitize_command_arg(lang);
        if !clean.is_empty() {
            send_line(stream, reply_rx, &format!("SET SELF LANGUAGE {clean}"), reply_timeout)
                .map_err(SpeakError::Desync)?;
            defaults.overridden = true;
        }
    } else if defaults.overridden {
        if let Some(ref lang) = defaults.language {
            let clean = sanitize_command_arg(lang);
            if !clean.is_empty() {
                send_line(stream, reply_rx, &format!("SET SELF LANGUAGE {clean}"), reply_timeout)
                    .map_err(SpeakError::Desync)?;
            }
        }
        if let Some(ref voice) = defaults.voice {
            let clean = sanitize_command_arg(voice);
            if !clean.is_empty() {
                send_line(
                    stream,
                    reply_rx,
                    &format!("SET SELF SYNTHESIS_VOICE {clean}"),
                    reply_timeout,
                )
                .map_err(SpeakError::Desync)?;
            }
        } else {
            send_line(stream, reply_rx, "SET SELF VOICE MALE1", reply_timeout)
                .map_err(SpeakError::Desync)?;
        }
        defaults.overridden = false;
    }

    let r_start =
        send_line(stream, reply_rx, "SPEAK", reply_timeout).map_err(SpeakError::Desync)?;
    if !r_start.is_ok() {
        return Err(SpeakError::Protocol(SpeechError::Backend(format!(
            "SSIP SPEAK rejected: {}",
            r_start.message
        ))));
    }

    *pending_id.lock().unwrap_or_else(|e| e.into_inner()) = Some(id);

    let payload = if ssml_enabled {
        Cow::Owned(build_ssml_with_marks(text))
    } else {
        Cow::Borrowed(text)
    };
    let stuffed = dot_stuff_payload(&payload);
    stream
        .write_all(stuffed.as_bytes())
        .and_then(|()| stream.flush())
        .map_err(|e| {
            SpeakError::Desync(SpeechError::Backend(format!("SSIP data write failed: {e}")))
        })?;

    let r_queued = reply_rx.recv_timeout(reply_timeout).map_err(|e| {
        SpeakError::Desync(match e {
            mpsc::RecvTimeoutError::Timeout => {
                SpeechError::Backend("SSIP SPEAK queue reply timed out".into())
            }
            mpsc::RecvTimeoutError::Disconnected => {
                SpeechError::Unavailable("speech-dispatcher connection closed".into())
            }
        })
    })?;
    if !r_queued.is_ok() {
        return Err(SpeakError::Protocol(SpeechError::Backend(format!(
            "SSIP SPEAK failed: {}",
            r_queued.message
        ))));
    }
    Ok(())
}
