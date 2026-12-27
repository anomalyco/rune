//! ICCCM `WM_NORMAL_HINTS` / `WM_HINTS`, `.Xresources` `RESOURCE_MANAGER` database, `local_hostname`,
//! and 1-RTT pipelined `atom_manager!` macro.

#![allow(unsafe_code)]

/// Returns the local machine hostname (replacing the external `gethostname` crate).
pub fn local_hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is a valid writable 256-byte buffer for POSIX `gethostname`.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return None;
    }
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8(buf[..len].to_vec()).ok()
}

pub mod properties {
    use super::super::conn::{ReplyCookie, VoidCookie, XcbConn};
    use super::super::errors::{ConnectionError, ParseError, ReplyError};
    use super::super::xproto::{AtomEnum, GetPropertyReply, PropMode, Window};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct AspectRatio {
        pub numerator: i32,
        pub denominator: i32,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum WmSizeHintsSpecification {
        UserSpecified,
        ProgramSpecified,
    }

    /// ICCCM §4.1.2.3 `WM_SIZE_HINTS` / `WM_NORMAL_HINTS` (18 `u32` words).
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct WmSizeHints {
        pub position: Option<(WmSizeHintsSpecification, i32, i32)>,
        pub size: Option<(WmSizeHintsSpecification, i32, i32)>,
        pub min_size: Option<(i32, i32)>,
        pub max_size: Option<(i32, i32)>,
        pub size_increment: Option<(i32, i32)>,
        pub aspect: Option<(AspectRatio, AspectRatio)>,
        pub base_size: Option<(i32, i32)>,
    }

    impl WmSizeHints {
        #[inline]
        pub const fn new() -> Self {
            Self {
                position: None,
                size: None,
                min_size: None,
                max_size: None,
                size_increment: None,
                aspect: None,
                base_size: None,
            }
        }

        /// Encodes into the ICCCM 18-word `WM_SIZE_HINTS` payload.
        pub fn to_words(&self) -> [u32; 18] {
            let mut w = [0u32; 18];
            let mut flags = 0u32;
            if let Some((spec, x, y)) = self.position {
                flags |= match spec {
                    WmSizeHintsSpecification::UserSpecified => 1 << 0,
                    WmSizeHintsSpecification::ProgramSpecified => 1 << 2,
                };
                w[1] = x as u32;
                w[2] = y as u32;
            }
            if let Some((spec, width, height)) = self.size {
                flags |= match spec {
                    WmSizeHintsSpecification::UserSpecified => 1 << 1,
                    WmSizeHintsSpecification::ProgramSpecified => 1 << 3,
                };
                w[3] = width as u32;
                w[4] = height as u32;
            }
            if let Some((min_w, min_h)) = self.min_size {
                flags |= 1 << 4;
                w[5] = min_w as u32;
                w[6] = min_h as u32;
            }
            if let Some((max_w, max_h)) = self.max_size {
                flags |= 1 << 5;
                w[7] = max_w as u32;
                w[8] = max_h as u32;
            }
            if let Some((inc_w, inc_h)) = self.size_increment {
                flags |= 1 << 6;
                w[9] = inc_w as u32;
                w[10] = inc_h as u32;
            }
            if let Some((min_a, max_a)) = self.aspect {
                flags |= 1 << 7;
                w[11] = min_a.numerator as u32;
                w[12] = min_a.denominator as u32;
                w[13] = max_a.numerator as u32;
                w[14] = max_a.denominator as u32;
            }
            if let Some((base_w, base_h)) = self.base_size {
                flags |= 1 << 8;
                w[15] = base_w as u32;
                w[16] = base_h as u32;
            }
            w[0] = flags;
            w
        }

        /// Writes `WM_NORMAL_HINTS` on `window`.
        pub fn set_normal_hints<'a>(
            &self,
            conn: &'a XcbConn,
            window: Window,
        ) -> Result<VoidCookie<'a>, ConnectionError> {
            let words = self.to_words();
            conn.change_property32(
                PropMode::REPLACE,
                window,
                AtomEnum::WM_NORMAL_HINTS,
                AtomEnum::WM_SIZE_HINTS,
                &words,
            )
        }
    }

    /// ICCCM §4.1.2.4 `WM_HINTS` (9 `u32` words; also accepts legacy 8-word pre-R4 properties
    /// with `window_group = None`), preserving untouched fields across read-modify-write.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct WmHints {
        raw: [u32; 9],
        pub window_group: Option<Window>,
        pub urgent: bool,
    }

    const WINDOW_GROUP_HINT: u32 = 1 << 6;
    const X_URGENCY_HINT: u32 = 1 << 8;

    /// Cookie wrapper for `WmHints::get`.
    pub struct WmHintsCookie<'a>(ReplyCookie<'a, GetPropertyReply>);

    impl WmHintsCookie<'_> {
        pub fn reply(self) -> Result<Option<WmHints>, ReplyError> {
            let prop = self.0.reply()?;
            Ok(WmHints::from_reply(&prop)?)
        }
    }

    impl WmHints {
        /// Requests the current `WM_HINTS` property from `window`.
        pub fn get<'a>(
            conn: &'a XcbConn,
            window: Window,
        ) -> Result<WmHintsCookie<'a>, ConnectionError> {
            Ok(WmHintsCookie(conn.get_property(
                false,
                window,
                AtomEnum::WM_HINTS,
                AtomEnum::WM_HINTS,
                0,
                9,
            )?))
        }

        /// Parses a `GetPropertyReply` for `WM_HINTS` (8-word legacy or 9-word standard).
        pub fn from_reply(reply: &GetPropertyReply) -> Result<Option<Self>, ParseError> {
            if reply.type_ == u32::from(AtomEnum::NONE) || reply.format == 0 {
                return Ok(None);
            }
            let Some(iter) = reply.value32() else {
                return Ok(None);
            };
            let words: Vec<u32> = iter.take(9).collect();
            if words.len() < 8 {
                return Ok(None);
            }
            let mut raw = [0u32; 9];
            raw[..words.len()].copy_from_slice(&words);
            let window_group = if words.len() >= 9 && (raw[0] & WINDOW_GROUP_HINT) != 0 {
                Some(raw[8])
            } else {
                raw[0] &= !WINDOW_GROUP_HINT;
                raw[8] = 0;
                None
            };
            let urgent = (raw[0] & X_URGENCY_HINT) != 0;
            Ok(Some(Self { raw, window_group, urgent }))
        }

        /// Encodes into the 9-word `WM_HINTS` payload.
        pub fn to_words(&self) -> [u32; 9] {
            let mut out = self.raw;
            if let Some(group) = self.window_group {
                out[0] |= WINDOW_GROUP_HINT;
                out[8] = group;
            } else {
                out[0] &= !WINDOW_GROUP_HINT;
                out[8] = 0;
            }
            if self.urgent {
                out[0] |= X_URGENCY_HINT;
            } else {
                out[0] &= !X_URGENCY_HINT;
            }
            out
        }

        /// Writes `WM_HINTS` on `window`.
        pub fn set<'a>(
            &self,
            conn: &'a XcbConn,
            window: Window,
        ) -> Result<VoidCookie<'a>, ConnectionError> {
            let words = self.to_words();
            conn.change_property32(
                PropMode::REPLACE,
                window,
                AtomEnum::WM_HINTS,
                AtomEnum::WM_HINTS,
                &words,
            )
        }
    }
}

pub mod resource_manager {
    use super::super::conn::XcbConn;
    use super::super::errors::ReplyError;
    use super::super::xproto::AtomEnum;

    /// Parsed `.Xresources` / `RESOURCE_MANAGER` key-value database.
    #[derive(Clone, Debug, Default)]
    pub struct Database {
        entries: Vec<(String, String)>,
    }

    impl Database {
        /// Parses raw `RESOURCE_MANAGER` / `.Xresources` bytes (last matching entry wins).
        pub fn new_from_data(data: &[u8]) -> Self {
            let mut db = Self::default();
            db.append_bytes(data);
            db
        }

        fn append_bytes(&mut self, data: &[u8]) {
            let text = String::from_utf8_lossy(data);
            let mut logical = String::new();
            for raw_line in text.lines() {
                let line = raw_line.trim_end_matches('\r');
                if let Some(prefix) = line.strip_suffix('\\') {
                    logical.push_str(prefix);
                    continue;
                }
                logical.push_str(line);
                let trimmed = logical.trim_start();
                if !trimmed.is_empty() && !trimmed.starts_with('!') && !trimmed.starts_with('#') {
                    if let Some((lhs, rhs)) = trimmed.split_once(':') {
                        let key = lhs.trim();
                        let val = rhs.trim();
                        if !key.is_empty() {
                            self.entries.push((key.to_owned(), val.to_owned()));
                        }
                    }
                }
                logical.clear();
            }
        }

        /// Queries the highest-precedence matching value for `(resource_name, resource_class)`
        /// following Xlib/Xrm §15.5 specificity (matching beats skipping, exact name beats class
        /// beats `?`, tight `.` beats loose `*`; later entry wins ties).
        pub fn get_string(&self, resource_name: &str, resource_class: &str) -> Option<&str> {
            let name_parts: Vec<&str> = resource_name.split('.').filter(|s| !s.is_empty()).collect();
            let class_parts: Vec<&str> =
                resource_class.split('.').filter(|s| !s.is_empty()).collect();
            let mut best: Option<(Vec<u8>, &str)> = None;
            for (pat, val) in &self.entries {
                if let Some(rank) = match_xrm_rank(pat, &name_parts, &class_parts) {
                    if best.as_ref().is_none_or(|(best_rank, _)| rank >= *best_rank) {
                        best = Some((rank, val.as_str()));
                    }
                }
            }
            best.map(|(_, val)| val)
        }
    }

    fn match_xrm_rank(pattern: &str, name: &[&str], class: &[&str]) -> Option<Vec<u8>> {
        if name.is_empty() {
            return None;
        }
        // Tokenize pattern into `(loose_before, component)` pairs.
        let mut tokens: Vec<(bool, &str)> = Vec::new();
        let bytes = pattern.as_bytes();
        let mut i = 0;
        let mut loose = false;
        while i < bytes.len() {
            if bytes[i] == b'.' {
                i += 1;
                continue;
            }
            if bytes[i] == b'*' {
                loose = true;
                i += 1;
                continue;
            }
            let start = i;
            while i < bytes.len() && bytes[i] != b'.' && bytes[i] != b'*' {
                i += 1;
            }
            tokens.push((loose, &pattern[start..i]));
            loose = false;
        }
        if tokens.is_empty() || loose {
            return None;
        }
        best_xrm_rank(&tokens, name, class)
    }

    #[inline]
    fn component_rank(loose: bool, comp: &str, name: &[&str], class: &[&str], idx: usize) -> Option<u8> {
        let base = if name.get(idx).copied() == Some(comp) {
            3
        } else if class.get(idx).copied() == Some(comp) {
            2
        } else if comp == "?" {
            1
        } else {
            return None;
        };
        Some(if loose { base } else { base + 3 })
    }

    /// Computes the lexicographically largest Xrm specificity rank in `O(tokens * name)` time
    /// without recursive backtracking.
    fn best_xrm_rank(tokens: &[(bool, &str)], name: &[&str], class: &[&str]) -> Option<Vec<u8>> {
        const MAX_XRM_DP_CELLS: usize = 4 * 1024 * 1024;
        let m = tokens.len();
        let n = name.len();
        if m > n {
            return None;
        }
        let stride = n + 1;
        let cells = (m + 1).checked_mul(stride)?;
        if cells > MAX_XRM_DP_CELLS {
            return None;
        }
        // `can_match[ti * stride + ni]` is true iff `tokens[ti..]` can match `name[ni..]`.
        let mut can_match = vec![false; cells];
        can_match[m * stride + n] = true;
        for ti in (0..m).rev() {
            let (loose, comp) = tokens[ti];
            let row = ti * stride;
            let next_row = (ti + 1) * stride;
            let max_ni = n - (m - ti);
            if loose {
                for ni in (0..=max_ni).rev() {
                    if can_match[next_row + ni + 1]
                        && component_rank(true, comp, name, class, ni).is_some()
                    {
                        can_match[row..=row + ni].fill(true);
                        break;
                    }
                }
            } else {
                for ni in 0..=max_ni {
                    if can_match[next_row + ni + 1]
                        && component_rank(false, comp, name, class, ni).is_some()
                    {
                        can_match[row + ni] = true;
                    }
                }
            }
        }
        if !can_match[0] {
            return None;
        }
        // Every matched component scores >= 1 while skipped components score 0, so taking the
        // earliest feasible position for each loose token yields the lexicographically largest rank.
        let mut best = vec![0u8; n];
        let mut ni = 0;
        for (ti, &(loose, comp)) in tokens.iter().enumerate() {
            let next_row = (ti + 1) * stride;
            if loose {
                let max_k = n - (m - ti);
                let mut matched = false;
                for k in ni..=max_k {
                    if can_match[next_row + k + 1]
                        && let Some(score) = component_rank(true, comp, name, class, k)
                    {
                        best[k] = score;
                        ni = k + 1;
                        matched = true;
                        break;
                    }
                }
                if !matched {
                    return None;
                }
            } else {
                best[ni] = component_rank(false, comp, name, class, ni)?;
                ni += 1;
            }
        }
        Some(best)
    }

    pub(crate) fn load_default_sources(
        resource_manager: &[u8],
        home: Option<&std::ffi::OsStr>,
        xenvironment: Option<&std::ffi::OsStr>,
        hostname: Option<&str>,
        mut read_file: impl FnMut(&std::path::Path) -> Option<Vec<u8>>,
    ) -> Database {
        let mut db = Database::default();
        if !resource_manager.is_empty() {
            db.append_bytes(resource_manager);
        } else if let Some(home) = home {
            let home_path = std::path::Path::new(home);
            if let Some(bytes) = read_file(&home_path.join(".Xresources")) {
                db.append_bytes(&bytes);
            } else if let Some(bytes) = read_file(&home_path.join(".Xdefaults")) {
                db.append_bytes(&bytes);
            }
        }
        if let Some(xenv) = xenvironment {
            if let Some(bytes) = read_file(std::path::Path::new(xenv)) {
                db.append_bytes(&bytes);
            }
        } else if let (Some(home), Some(host)) = (home, hostname)
            && !host.is_empty()
        {
            let path = std::path::Path::new(home).join(format!(".Xdefaults-{host}"));
            if let Some(bytes) = read_file(&path) {
                db.append_bytes(&bytes);
            }
        }
        db
    }

    /// Loads `RESOURCE_MANAGER` from the default screen's root window (matching Xlib /
    /// `xcb_xrm_database_from_default` fallback order: `RESOURCE_MANAGER` ->
    /// `$HOME/.Xresources` -> `$HOME/.Xdefaults`, then merged with `$XENVIRONMENT` if set,
    /// otherwise `$HOME/.Xdefaults-<hostname>`).
    pub fn new_from_default(conn: &XcbConn) -> Result<Database, ReplyError> {
        let mut rm_bytes = Vec::new();
        if let Some(screen) = conn.setup().roots.first() {
            let reply = conn
                .get_property(
                    false,
                    screen.root,
                    AtomEnum::RESOURCE_MANAGER,
                    AtomEnum::STRING,
                    0,
                    1 << 20,
                )?
                .reply()?;
            if reply.format == 8 && reply.type_ == u32::from(AtomEnum::STRING) {
                rm_bytes = reply.value;
            }
        }
        let home = std::env::var_os("HOME");
        let xenv = std::env::var_os("XENVIRONMENT");
        let host = if xenv.is_none() { super::local_hostname() } else { None };
        Ok(load_default_sources(
            &rm_bytes,
            home.as_deref(),
            xenv.as_deref(),
            host.as_deref(),
            |p| std::fs::read(p).ok(),
        ))
    }
}

/// Pipelined 1-RTT atom-interning macro matching `x11rb::atom_manager!`.
#[macro_export]
#[doc(hidden)]
macro_rules! x11_atom_manager {
    (
        $(#[$meta:meta])*
        $vis:vis $struct_name:ident : $cookie_name:ident {
            $(
                $field:ident $(: $name:expr)?,
            )*
        }
    ) => {
        $(#[$meta])*
        #[allow(non_snake_case)]
        #[derive(Clone, Copy, Debug)]
        $vis struct $struct_name {
            $(pub $field: $crate::xproto::Atom,)*
        }

        #[allow(non_snake_case)]
        $vis struct $cookie_name<'a> {
            $($field: $crate::ReplyCookie<'a, $crate::xproto::InternAtomReply>,)*
        }

        impl $struct_name {
            /// Pipelined 1-RTT interning of every declared atom (zero flushes between requests).
            $vis fn new<'a>(
                conn: &'a $crate::XcbConn,
            ) -> Result<$cookie_name<'a>, $crate::ConnectionError> {
                Ok($cookie_name {
                    $($field: conn.intern_atom(
                        false,
                        $crate::x11_atom_manager!(@name $field $(, $name)?),
                    )?,)*
                })
            }
        }

        impl $cookie_name<'_> {
            /// Awaits all pipelined `InternAtom` replies in order.
            $vis fn reply(self) -> Result<$struct_name, $crate::ReplyError> {
                Ok($struct_name {
                    $($field: self.$field.reply()?.atom,)*
                })
            }
        }
    };
    (@name $field:ident) => {
        stringify!($field).as_bytes()
    };
    (@name $field:ident, $name:expr) => {
        $name
    };
}