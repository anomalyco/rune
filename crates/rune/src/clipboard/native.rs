//! The OS clipboard: one worker thread over arboard (or, on Linux without the `x11` feature,
//! wl-clipboard-rs: `clipboard::wayland`), and the per-OS reads and writes.

use super::*;

impl Client {
    pub(super) fn read_for(&self, purpose: Purpose) {
        send_request(Request::Read { purpose, reply: self.sender.clone(), wake: self.wake.clone() });
    }
    pub(crate) fn flush_core(&self, rt: &mut crate::runtime::RuntimeCore) {
        if rt.edit.has_clipboard() { return flush_memory(rt); }
        #[cfg(test)]
        if let Some(m) = &self.memory { return flush_to_memory(rt, m); }
        #[cfg(target_os = "linux")]
        self.flush_primary(rt);
        // Nothing to clear before the first write.
        if std::mem::take(&mut rt.edit.clear_secret_request) && let Some(slot) = WORKER.get() {
            slot.send_if_running(Request::Clear(None));
        }
        if let Some(mut copy) = rt.copy_request.take() {
            if try_write_wayland_focused(&copy) {
                #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
                if let Some(slot) = WORKER.get() {
                    slot.note_external_write();
                }
                if let Some(id) = copy.copy_image_id()
                    && self.sender.send(Reply::CopyImage { id, result: Ok(()) }).is_ok()
                {
                    (self.wake)();
                }
            } else {
                if let Some(id) = copy.copy_image_id() {
                    copy.attach_copy_reply(CopyReply { id, sender: self.sender.clone(), wake: self.wake.clone() });
                }
                global_slot().send_write(copy, Some(Notify { changed: self.changed.clone(), wake: self.wake.clone() }), revision());
            }
        }
        if let Some(target) = rt.edit.paste_request.take() { self.read_for(Purpose::paste(rt, target)); }
        for id in std::mem::take(&mut rt.edit.read_requests) { self.read_for(Purpose::Read(id)); }
        for id in std::mem::take(&mut rt.edit.format_list_requests) {
            send_request(Request::Formats { id, reply: self.sender.clone(), wake: self.wake.clone() });
        }
        for (id, mime) in std::mem::take(&mut rt.edit.format_read_requests) {
            send_request(Request::ReadFormat { id, mime, reply: self.sender.clone(), wake: self.wake.clone() });
        }
        #[cfg(target_os = "linux")]
        {
            for id in std::mem::take(&mut rt.edit.primary_read_requests) {
                send_request(Request::ReadPrimary { id, reply: self.sender.clone(), wake: self.wake.clone() });
            }
            for (id, mime) in std::mem::take(&mut rt.edit.primary_format_read_requests) {
                if !is_valid_mime(&mime) {
                    if self.sender.send(Reply::FormatData { id, data: None }).is_ok() { (self.wake)(); }
                } else {
                    send_request(Request::ReadPrimaryFormat { id, mime, reply: self.sender.clone(), wake: self.wake.clone() });
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            for id in std::mem::take(&mut rt.edit.primary_read_requests) {
                if self.sender.send(Reply::PrimaryText { id, text: None }).is_ok() { (self.wake)(); }
            }
            for (id, _mime) in std::mem::take(&mut rt.edit.primary_format_read_requests) {
                if self.sender.send(Reply::FormatData { id, data: None }).is_ok() { (self.wake)(); }
            }
        }
    }
}

const DIRECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Attempts to write `copy` directly through winit's Wayland `wl_data_device` when focused,
/// avoiding spawning the clipboard worker or opening a second data-control connection.
fn try_write_wayland_focused(copy: &ClipboardWrite) -> bool {
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    {
        if copy.is_secret() || copy.has_pending_image() || copy.has_own_pills() {
            return false;
        }
        let offer = match copy.clipboard_offer() {
            Some(offer) => offer.clone(),
            None => ClipboardOffer::from_content(copy.content()),
        };
        crate::platform::wayland::drop::try_write_focused(&offer, false)
    }
    #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))))]
    {
        let _ = copy;
        false
    }
}

/// The clipboard worker's answer to a synchronous call. Where the display's data device carries
/// or owns the clipboard (`clipboard::wayland`), the UI thread answers the worker, so a call made
/// on it pumps the device while it waits instead of waiting out the timeout.
fn direct_wait<T>(rx: &mpsc::Receiver<T>) -> Result<T, mpsc::RecvTimeoutError> {
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    if crate::platform::wayland::drop::has_clipboard() || crate::platform::wayland::drop::owns_clipboard() {
        let until = crate::time::now() + DIRECT_TIMEOUT;
        loop {
            match rx.recv_timeout(Duration::from_millis(5)) {
                Err(mpsc::RecvTimeoutError::Timeout) if crate::time::now() < until => crate::platform::wayland::drop::pump_clipboard(),
                answer => return answer,
            }
        }
    }
    rx.recv_timeout(DIRECT_TIMEOUT)
}

/// Writes every MIME format in `offer` to the OS clipboard in one atomic copy through the shared
/// clipboard worker (or directly on winit's `wl_data_device` when called on the Wayland UI thread
/// with a live input serial). Prefer [`Tx::copy_formats`](crate::Tx::copy_formats) inside UI
/// handlers so the event thread never waits on OS clipboard I/O.
pub fn clipboard_write_formats(offer: ClipboardOffer) -> Result<(), CopyError> {
    if offer.is_empty() {
        offer.fire_lost();
        return Err(CopyError::Failed("clipboard offer is empty".into()));
    }
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    if crate::platform::wayland::drop::try_write_focused(&offer, false) {
        if let Some(slot) = WORKER.get() {
            slot.note_external_write();
        }
        return Ok(());
    }
    let (reply, rx) = mpsc::channel();
    if !global_slot().send_write_direct(offer.clone(), reply) {
        offer.fire_lost();
        return Err(CopyError::Failed("clipboard worker stopped".into()));
    }
    direct_wait(&rx).unwrap_or_else(|_| {
        offer.fire_lost();
        Err(CopyError::Failed("clipboard write timed out".into()))
    })
}

/// Lists the MIME types currently offered by the OS clipboard through the shared clipboard worker.
/// Prefer [`Tx::clipboard_formats`](crate::Tx::clipboard_formats) inside UI handlers so the event
/// thread never waits on OS clipboard I/O.
pub fn clipboard_available_formats() -> Vec<String> {
    let (reply, rx) = mpsc::channel();
    if !send_request(Request::FormatsDirect { reply }) {
        return Vec::new();
    }
    direct_wait(&rx).unwrap_or_default()
}

/// Reads the raw bytes for `mime` from the OS clipboard through the shared clipboard worker.
/// Prefer [`Tx::read_clipboard_format`](crate::Tx::read_clipboard_format) inside UI handlers so
/// the event thread never waits on OS clipboard I/O.
pub fn clipboard_read_format(mime: &str) -> Option<Vec<u8>> {
    if !is_valid_mime(mime) {
        return None;
    }
    let (reply, rx) = mpsc::channel();
    if !send_request(Request::ReadFormatDirect { mime: mime.to_owned(), reply }) {
        return None;
    }
    direct_wait(&rx).ok().flatten()
}

/// Reads plain text from the Linux primary selection (`PRIMARY`) through the shared clipboard
/// worker. Returns `None` on platforms without a primary selection (Windows, macOS, Android, iOS).
/// Prefer [`Tx::read_primary_selection`](crate::Tx::read_primary_selection) inside UI handlers so
/// the event thread never waits on OS clipboard I/O.
pub fn clipboard_read_primary() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let (reply, rx) = mpsc::channel();
        if !send_request(Request::ReadPrimaryDirect { reply }) {
            return None;
        }
        direct_wait(&rx).ok().flatten()
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Reads raw bytes for `mime` from the Linux primary selection (`PRIMARY`) through the shared
/// clipboard worker. Returns `None` on platforms without a primary selection. Prefer
/// [`Tx::read_primary_selection_format`](crate::Tx::read_primary_selection_format) inside UI
/// handlers so the event thread never waits on OS clipboard I/O.
pub fn clipboard_read_primary_format(mime: &str) -> Option<Vec<u8>> {
    if !is_valid_mime(mime) {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        let (reply, rx) = mpsc::channel();
        if !send_request(Request::ReadPrimaryFormatDirect { mime: mime.to_owned(), reply }) {
            return None;
        }
        direct_wait(&rx).ok().flatten()
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

#[cfg(any(test, all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))))]
pub(super) use super::worker::SelectionOwnership;
#[cfg(test)]
pub(super) use super::worker::Worker;
pub(super) use super::worker::WorkerSlot;

static WORKER: OnceLock<WorkerSlot> = OnceLock::new();
#[cfg(all(test, any(target_os = "macos", target_os = "windows", all(unix, not(any(target_os = "ios", target_os = "android"))))))]
pub(super) fn worker_started() -> bool { WORKER.get().is_some_and(WorkerSlot::is_running) }

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
enum LinuxBoard {
    Wayland(super::wayland::DataControlBoard),
    #[cfg(x11)]
    X11(super::x11::wire::X11Board),
    #[cfg(x11)]
    Arboard(arboard::Clipboard),
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
impl LinuxBoard {
    fn open() -> Option<Self> {
        if let Some(wl) = super::wayland::DataControlBoard::open() {
            return Some(Self::Wayland(wl));
        }
        #[cfg(x11)]
        {
            if let Some(x) = super::x11::wire::X11Board::open() {
                return Some(Self::X11(x));
            }
            if let Ok(ab) = arboard::Clipboard::new() {
                return Some(Self::Arboard(ab));
            }
        }
        super::wayland::DataControlBoard::window_device().map(Self::Wayland)
    }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
impl Backend for LinuxBoard {
    fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> {
        match self {
            Self::Wayland(b) => b.write(copy),
            #[cfg(x11)]
            Self::X11(b) => b.write(copy),
            #[cfg(x11)]
            Self::Arboard(b) => b.write(copy),
        }
    }
    fn write_offer(&mut self, offer: &ClipboardOffer, secret: bool) -> Result<(), String> {
        match self {
            Self::Wayland(b) => b.write_offer(offer, secret),
            #[cfg(x11)]
            Self::X11(b) => b.write_offer(offer, secret),
            #[cfg(x11)]
            Self::Arboard(b) => b.write_offer(offer, secret),
        }
    }
    fn text(&mut self) -> Option<Zeroizing<String>> {
        match self {
            Self::Wayland(b) => b.text(),
            #[cfg(x11)]
            Self::X11(b) => b.text(),
            #[cfg(x11)]
            Self::Arboard(b) => b.text(),
        }
    }
    fn content(&mut self, all: bool) -> Option<ClipboardContent> {
        match self {
            Self::Wayland(b) => b.content(all),
            #[cfg(x11)]
            Self::X11(b) => b.content(all),
            #[cfg(x11)]
            Self::Arboard(b) => b.content(all),
        }
    }
    fn available_formats(&mut self) -> Vec<String> {
        match self {
            Self::Wayland(b) => b.available_formats(),
            #[cfg(x11)]
            Self::X11(b) => b.available_formats(),
            #[cfg(x11)]
            Self::Arboard(b) => b.available_formats(),
        }
    }
    fn read_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        match self {
            Self::Wayland(b) => b.read_format(mime),
            #[cfg(x11)]
            Self::X11(b) => b.read_format(mime),
            #[cfg(x11)]
            Self::Arboard(b) => b.read_format(mime),
        }
    }
    fn primary_text(&mut self) -> Option<String> {
        match self {
            Self::Wayland(b) => b.primary_text(),
            #[cfg(x11)]
            Self::X11(b) => b.primary_text(),
            #[cfg(x11)]
            Self::Arboard(b) => b.primary_text(),
        }
    }
    fn read_primary_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        match self {
            Self::Wayland(b) => b.read_primary_format(mime),
            #[cfg(x11)]
            Self::X11(b) => b.read_primary_format(mime),
            #[cfg(x11)]
            Self::Arboard(b) => b.read_primary_format(mime),
        }
    }
    fn revision(&self) -> Option<u64> {
        match self {
            Self::Wayland(b) => b.revision(),
            #[cfg(x11)]
            Self::X11(b) => b.revision(),
            #[cfg(x11)]
            Self::Arboard(b) => b.revision(),
        }
    }
    fn clear(&mut self) -> Result<(), String> {
        match self {
            Self::Wayland(b) => b.clear(),
            #[cfg(x11)]
            Self::X11(b) => b.clear(),
            #[cfg(x11)]
            Self::Arboard(b) => Backend::clear(b),
        }
    }
    fn handles_own_lost_notice(&self) -> bool {
        match self {
            Self::Wayland(b) => b.handles_own_lost_notice(),
            #[cfg(x11)]
            Self::X11(b) => b.handles_own_lost_notice(),
            #[cfg(x11)]
            Self::Arboard(b) => b.handles_own_lost_notice(),
        }
    }
    fn holds_selection(&self) -> bool {
        match self {
            Self::Wayland(b) => b.holds_selection(),
            #[cfg(x11)]
            Self::X11(b) => b.holds_selection(),
            #[cfg(x11)]
            Self::Arboard(b) => b.holds_selection(),
        }
    }
    fn set_ownership_wake(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        match self {
            Self::Wayland(b) => b.set_ownership_wake(wake),
            #[cfg(x11)]
            Self::X11(b) => b.set_ownership_wake(wake),
            #[cfg(x11)]
            Self::Arboard(b) => b.set_ownership_wake(wake),
        }
    }
    fn is_alive(&self) -> bool {
        match self {
            Self::Wayland(b) => b.is_alive(),
            #[cfg(x11)]
            Self::X11(b) => b.is_alive(),
            #[cfg(x11)]
            Self::Arboard(b) => b.is_alive(),
        }
    }
}

fn build_global_slot() -> WorkerSlot {
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    { WorkerSlot::with_open(LinuxBoard::open, true) }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    { WorkerSlot::with_open(|| arboard::Clipboard::new().ok(), true) }
    #[cfg(target_os = "ios")]
    { WorkerSlot::with_open(ios::open, true) }
    #[cfg(target_os = "android")]
    { WorkerSlot::with_open(android::open, true) }
}

fn global_slot() -> &'static WorkerSlot { WORKER.get_or_init(build_global_slot) }

fn send_request(request: Request) -> bool { global_slot().send(request) }

/// Sets the process-wide idle keep-alive for the shared native clipboard worker (`App::clipboard_keep_alive`).
#[doc(hidden)]
pub fn set_keep_alive(keep_alive: Option<Duration>) {
    global_slot().set_keep_alive(keep_alive);
    #[cfg(target_os = "linux")]
    super::primary::wake();
}

/// Current process-wide idle keep-alive for the shared native clipboard worker.
#[doc(hidden)]
pub fn keep_alive() -> Option<Duration> { WORKER.get().and_then(WorkerSlot::keep_alive) }

/// Called by the shared event-loop exit path, including overlay-only applications.
/// `clipboard::clear_secret_now`: the worker clears the last secret if it still holds the clipboard.
#[cfg(target_os = "windows")]
pub(super) fn clear_secret_now() {
    if let Some(slot) = WORKER.get() { slot.send_if_running(Request::Clear(None)); }
}

pub(super) fn shutdown() {
    if let Some(slot) = WORKER.get() { slot.shutdown(); }
    #[cfg(target_os = "linux")]
    super::primary::shutdown();
}

#[cfg(not(any(target_os = "ios", target_os = "android", wayland_only)))]
impl Backend for arboard::Clipboard {
    fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> { write(self, copy) }
    fn write_offer(&mut self, offer: &ClipboardOffer, secret: bool) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        {
            let _ = secret;
            general_pasteboard()
                .ok_or_else(|| "system pasteboard unavailable".to_string())
                .and_then(|pb| macos::write_offer(&pb, offer))
        }
        #[cfg(target_os = "windows")]
        {
            super::windows::win32::write_offer(offer, secret)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = secret;
            self.write(&ClipboardWrite::new(offer.to_content()))
        }
    }
    fn text(&mut self) -> Option<Zeroizing<String>> { self.get_text().ok().map(Zeroizing::new) }
    #[cfg(target_os = "macos")]
    fn content(&mut self, all: bool) -> Option<ClipboardContent> {
        general_pasteboard().and_then(|pb| macos::read(&pb, all))
    }
    /// Text, HTML, and with `all` an image, files, and (on Windows) advertised MIME formats; RTF
    /// isn't read here. Windows reads `PNG` verbatim or decodes `CF_DIBV5`/`CF_DIB` directly
    /// (falling back to arboard only for size-validated legacy bit depths/RLE); Linux reads
    /// pixels through arboard (`image/png`), encoded as PNG again.
    #[cfg(not(target_os = "macos"))]
    fn content(&mut self, all: bool) -> Option<ClipboardContent> {
        let text = self.text();
        #[cfg(target_os = "windows")]
        let html = super::windows::win32::read_html().or_else(|| self.get().html().ok());
        #[cfg(not(target_os = "windows"))]
        let html = self.get().html().ok();
        #[cfg(target_os = "windows")]
        let image = if all {
            match super::windows::win32::read_image() {
                super::windows::win32::ImageRead::Image(img) => Some(img),
                super::windows::win32::ImageRead::Unsupported => self.get_image().ok().and_then(|i| {
                    u32::try_from(i.width)
                        .ok()
                        .zip(u32::try_from(i.height).ok())
                        .and_then(|(w, h)| ClipboardImage::from_rgba(w, h, &i.bytes))
                }),
                super::windows::win32::ImageRead::None => None,
            }
        } else {
            None
        };
        #[cfg(all(unix, not(any(target_os = "ios", target_os = "android"))))]
        let image = all.then(|| self.get_image().ok()).flatten()
            .and_then(|i| u32::try_from(i.width).ok().zip(u32::try_from(i.height).ok()).and_then(|(w, h)| ClipboardImage::from_rgba(w, h, &i.bytes)));
        #[cfg(not(any(target_os = "windows", all(unix, not(any(target_os = "ios", target_os = "android"))))))]
        let image: Option<ClipboardImage> = None;
        let files = if all { self.get().file_list().unwrap_or_default() } else { Vec::new() };
        #[cfg(target_os = "windows")]
        let offered_types = if all { super::windows::win32::available_formats() } else { Vec::new() };
        #[cfg(not(target_os = "windows"))]
        let offered_types = Vec::new();
        ClipboardContent::from_read_forms(ReadForms {
            text,
            html,
            image,
            files,
            offered_types,
            ..ReadForms::default()
        })
    }
    fn available_formats(&mut self) -> Vec<String> {
        #[cfg(target_os = "macos")]
        { general_pasteboard().map(|pb| macos::available_formats(&pb)).unwrap_or_default() }
        #[cfg(target_os = "windows")]
        { super::windows::win32::available_formats() }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        { self.content(true).map(|c| ClipboardOffer::from_content(&c).format_names()).unwrap_or_default() }
    }
    fn read_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        #[cfg(target_os = "macos")]
        { general_pasteboard().and_then(|pb| macos::read_format(&pb, mime)) }
        #[cfg(target_os = "windows")]
        { super::windows::win32::read_format(mime) }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        { self.content(true).and_then(|c| ClipboardOffer::from_content(&c).resolve(mime)) }
    }
    fn primary_text(&mut self) -> Option<String> {
        #[cfg(all(target_os = "linux", not(wayland_only)))]
        {
            use arboard::{GetExtLinux, LinuxClipboardKind};
            self.get().clipboard(LinuxClipboardKind::Primary).text().ok().filter(|t| !t.is_empty())
        }
        #[cfg(not(all(target_os = "linux", not(wayland_only))))]
        { None }
    }
    fn read_primary_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        is_plain_text_mime(mime).then(|| self.primary_text().map(String::into_bytes)).flatten()
    }
    fn revision(&self) -> Option<u64> {
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
        { None }
        #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))))]
        { revision() }
    }
    fn clear(&mut self) -> Result<(), String> { arboard::Clipboard::clear(self).map_err(|e| e.to_string()) }
}

#[cfg(not(any(target_os = "ios", target_os = "android", wayland_only)))]
fn write(cb: &mut arboard::Clipboard, copy: &ClipboardWrite) -> Result<(), String> {
    let content = &copy.content;
    if copy.clear_after.is_none() && content.is_rich() {
        #[cfg(target_os = "macos")]
        { return general_pasteboard().ok_or_else(|| "system pasteboard unavailable".to_string()).and_then(|pb| macos::write(&pb, content)); }
        #[cfg(target_os = "windows")]
        {
            let custom_or_multi = content.custom_types().next().is_some()
                || (!content.files().is_empty() && (!content.text().is_empty() || content.html().is_some() || content.image().is_some()))
                || (content.image().is_some() && (!content.text().is_empty() || content.html().is_some()))
                || content.rtf().is_some();
            if custom_or_multi {
                return super::windows::win32::write_offer(&ClipboardOffer::from_content(content), false);
            }
            return write_one_form(cb, copy);
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        return write_one_form(cb, copy);
    }
    write_text(cb, copy).map_err(|e| e.to_string())
}

/// Windows and Linux hold one of Rune's forms per write: the files, else the image, else HTML
/// beside the text (CF_HTML, `text/html`), else the text. RTF isn't written.
///
/// An image write never falls through to `set_text` when pixel extraction fails: returning an
/// error leaves the existing clipboard contents untouched instead of wiping them with empty text.
#[cfg(any(target_os = "windows", x11))]
pub(super) enum OneForm<'a> {
    Files(&'a [std::path::PathBuf]),
    Image { png: &'a [u8], width: u32, height: u32, rgba: std::borrow::Cow<'a, [u8]> },
    Html(&'a str, &'a str),
    Text(&'a str),
}

#[cfg(any(target_os = "windows", x11))]
pub(super) fn prepare_one_form(copy: &ClipboardWrite) -> Result<OneForm<'_>, String> {
    let content = &copy.content;
    if !content.files().is_empty() { return Ok(OneForm::Files(content.files())); }
    if let Some(image) = content.image() {
        let (width, height, rgba) = extract_image_rgba(image, copy.encoded_rgba.as_ref())?;
        return Ok(OneForm::Image { png: image.png(), width, height, rgba });
    }
    match content.html() {
        Some(html) => Ok(OneForm::Html(html, content.text())),
        None => Ok(OneForm::Text(content.text())),
    }
}

#[cfg(any(target_os = "windows", x11))]
fn write_one_form(cb: &mut arboard::Clipboard, copy: &ClipboardWrite) -> Result<(), String> {
    let error = |e: arboard::Error| e.to_string();
    match prepare_one_form(copy)? {
        OneForm::Files(files) => cb.set().file_list(files).map_err(error),
        OneForm::Image { png, width, height, rgba } => {
            #[cfg(target_os = "windows")]
            {
                let _ = cb;
                super::windows::win32::write_image(png, width, height, &rgba)
            }
            #[cfg(not(target_os = "windows"))]
            {
                let _ = png;
                cb.set_image(arboard::ImageData { width: width as usize, height: height as usize, bytes: rgba }).map_err(error)
            }
        }
        OneForm::Html(html, text) => cb.set().html(html, Some(text)).map_err(error),
        OneForm::Text(text) => cb.set_text(text).map_err(error),
    }
}

/// Returns straight-alpha sRGB RGBA8 for `image`, borrowing the pre-encoded buffer carried by
/// `ClipboardWrite` when it matches so `Tx::copy_image` skips decoding its freshly encoded PNG.
#[cfg(any(target_os = "windows", x11))]
fn extract_image_rgba<'a>(
    image: &ClipboardImage,
    pre: Option<&'a (u32, u32, Arc<[u8]>)>,
) -> Result<(u32, u32, std::borrow::Cow<'a, [u8]>), String> {
    if let Some((w, h, bytes)) = pre
        && (*w, *h) == image.size()
        && usize::try_from(*w)
            .ok()
            .and_then(|w| usize::try_from(*h).ok().and_then(|h| w.checked_mul(h)?.checked_mul(4)))
            == Some(bytes.len())
    {
        return Ok((*w, *h, std::borrow::Cow::Borrowed(bytes)));
    }
    let rgba = image.to_rgba().ok_or_else(|| "failed to decode clipboard image".to_string())?;
    Ok((rgba.width(), rgba.height(), std::borrow::Cow::Owned(rgba.into_raw())))
}

#[cfg(not(any(target_os = "ios", target_os = "android", wayland_only)))]
fn write_text(cb: &mut arboard::Clipboard, copy: &ClipboardWrite) -> Result<(), arboard::Error> {
    let text = copy.content.text();
    if copy.clear_after.is_none() { return cb.set_text(text); }
    #[cfg(target_os = "macos")]
    { use arboard::SetExtApple; return cb.set().exclude_from_history().text(text); }
    #[cfg(target_os = "windows")]
    { use arboard::SetExtWindows; return cb.set().exclude_from_monitoring().text(text); }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    { use arboard::SetExtLinux; return cb.set().exclude_from_history().text(text); }
    #[allow(unreachable_code)]
    cb.set_text(text)
}

/// The system pasteboard, or `None` when this process has no window server session (over ssh
/// to a Mac no one is logged in to), where `+generalPasteboard` returns nil.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(super) fn general_pasteboard() -> Option<objc2::rc::Retained<objc2_app_kit::NSPasteboard>> {
    use objc2::ClassType;
    // SAFETY: a class method with no arguments that returns the shared pasteboard or nil.
    unsafe { objc2::msg_send![objc2_app_kit::NSPasteboard::class(), generalPasteboard] }
}

#[allow(unsafe_code)]
pub(super) fn revision() -> Option<u64> {
    #[cfg(target_os = "macos")]
    { return general_pasteboard().map(|pb| pb.changeCount() as u64); }
    #[cfg(target_os = "ios")]
    { return ios::revision(); }
    #[cfg(target_os = "windows")]
    // SAFETY: `GetClipboardSequenceNumber` takes no pointers and is safe to call from any thread.
    { return Some(unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() } as u64); }
    #[cfg(target_os = "android")]
    { return crate::platform::android::clipboard_revision(); }
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    { return super::watch::linux_revision(); }
    #[allow(unreachable_code)]
    None
}

