//! Explicit WHATWG URL state machine parser (WHATWG URL Standard §4.3).

pub(crate) mod builder;

use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;
use core::mem;

use crate::Url;
use crate::error::ParseError;
use crate::host::{Host, parse_host};
use crate::percent::{CONTROLS, FRAGMENT, PATH, QUERY, SPECIAL_QUERY, USERINFO};

use builder::{
    ParsedPath, UrlBuilder, default_port, encode_char, is_normalized_windows_drive_letter,
    is_windows_drive_letter, path_from_url, preprocess_input, push_path_segment, shorten_path,
    starts_with_windows_drive_letter,
};

/// Parses `input` as a WHATWG URL, optionally resolved against `base`.
pub(crate) fn parse_url(input: &str, base: Option<&Url>) -> Result<Url, ParseError> {
    let cleaned = preprocess_input(input);
    let mut parser = Parser {
        input: &cleaned,
        pointer: 0,
        state: State::SchemeStart,
        base,
        url: UrlBuilder::new(),
        buffer: String::new(),
        at_sign_seen: false,
        inside_brackets: false,
        password_token_seen: false,
    };
    parser.run()?;
    parser.url.finish()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    SchemeStart,
    Scheme,
    NoScheme,
    SpecialRelativeOrAuthority,
    PathOrAuthority,
    Relative,
    RelativeSlash,
    SpecialAuthoritySlashes,
    SpecialAuthorityIgnoreSlashes,
    Authority,
    Host,
    Port,
    File,
    FileSlash,
    FileHost,
    PathStart,
    Path,
    OpaquePath,
    Query,
    Fragment,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Control {
    Continue,
    Reconsume,
    Done,
}

struct Parser<'a> {
    input: &'a str,
    pointer: usize,
    state: State,
    base: Option<&'a Url>,
    url: UrlBuilder,
    buffer: String,
    at_sign_seen: bool,
    inside_brackets: bool,
    password_token_seen: bool,
}

impl<'a> Parser<'a> {
    fn run(&mut self) -> Result<(), ParseError> {
        loop {
            let c = self.input[self.pointer..].chars().next();
            match self.step(c)? {
                Control::Continue => match c {
                    Some(ch) => self.pointer += ch.len_utf8(),
                    None => return Ok(()),
                },
                Control::Reconsume => {}
                Control::Done => return Ok(()),
            }
        }
    }

    #[inline]
    fn remaining(&self) -> &'a str {
        &self.input[self.pointer..]
    }

    #[inline]
    fn after_ascii_is(&self, byte: u8) -> bool {
        self.input.as_bytes().get(self.pointer + 1) == Some(&byte)
    }

    #[inline]
    fn is_authority_end(&self, c: Option<char>) -> bool {
        matches!(c, None | Some('/' | '?' | '#')) || (self.url.is_special() && c == Some('\\'))
    }

    fn step(&mut self, c: Option<char>) -> Result<Control, ParseError> {
        match self.state {
            State::SchemeStart => Ok(self.step_scheme_start(c)),
            State::Scheme => Ok(self.step_scheme(c)),
            State::NoScheme => self.step_no_scheme(c),
            State::SpecialRelativeOrAuthority => Ok(self.step_special_relative_or_authority(c)),
            State::PathOrAuthority => Ok(self.step_path_or_authority(c)),
            State::Relative => Ok(self.step_relative(c)),
            State::RelativeSlash => Ok(self.step_relative_slash(c)),
            State::SpecialAuthoritySlashes => Ok(self.step_special_authority_slashes(c)),
            State::SpecialAuthorityIgnoreSlashes => Ok(self.step_special_authority_ignore(c)),
            State::Authority => self.step_authority(c),
            State::Host => self.step_host(c),
            State::Port => self.step_port(c),
            State::File => Ok(self.step_file(c)),
            State::FileSlash => Ok(self.step_file_slash(c)),
            State::FileHost => self.step_file_host(c),
            State::PathStart => Ok(self.step_path_start(c)),
            State::Path => Ok(self.step_path(c)),
            State::OpaquePath => Ok(self.step_opaque_path(c)),
            State::Query => Ok(self.step_query(c)),
            State::Fragment => Ok(self.step_fragment(c)),
        }
    }

    fn step_scheme_start(&mut self, c: Option<char>) -> Control {
        if let Some(ch) = c
            && ch.is_ascii_alphabetic()
        {
            self.buffer.push(ch.to_ascii_lowercase());
            self.state = State::Scheme;
            Control::Continue
        } else {
            self.state = State::NoScheme;
            Control::Reconsume
        }
    }

    fn step_scheme(&mut self, c: Option<char>) -> Control {
        match c {
            Some(ch) if ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.') => {
                self.buffer.push(ch.to_ascii_lowercase());
                Control::Continue
            }
            Some(':') => {
                self.url.scheme = mem::take(&mut self.buffer);
                if self.url.scheme == "file" {
                    self.state = State::File;
                } else if self.url.is_special()
                    && self.base.is_some_and(|b| b.scheme() == self.url.scheme)
                {
                    self.state = State::SpecialRelativeOrAuthority;
                } else if self.url.is_special() {
                    self.state = State::SpecialAuthoritySlashes;
                } else if self.after_ascii_is(b'/') {
                    self.state = State::PathOrAuthority;
                    self.pointer += 1;
                } else {
                    self.url.path = ParsedPath::Opaque(String::new());
                    self.state = State::OpaquePath;
                }
                Control::Continue
            }
            _ => {
                self.buffer.clear();
                self.state = State::NoScheme;
                self.pointer = 0;
                Control::Reconsume
            }
        }
    }

    fn step_no_scheme(&mut self, c: Option<char>) -> Result<Control, ParseError> {
        let Some(base) = self.base else {
            return Err(ParseError::RelativeUrlWithoutBase);
        };
        if base.has_opaque_path {
            if c != Some('#') {
                return Err(ParseError::RelativeUrlWithCannotBeABaseBase);
            }
            self.url.scheme = base.scheme().to_owned();
            self.url.path = path_from_url(base);
            self.url.query = base.query().map(ToOwned::to_owned);
            self.url.fragment = Some(String::new());
            self.state = State::Fragment;
            return Ok(Control::Continue);
        }
        self.state = if base.scheme() == "file" {
            State::File
        } else {
            State::Relative
        };
        Ok(Control::Reconsume)
    }

    fn step_special_relative_or_authority(&mut self, c: Option<char>) -> Control {
        if c == Some('/') && self.after_ascii_is(b'/') {
            self.state = State::SpecialAuthorityIgnoreSlashes;
            self.pointer += 1;
            Control::Continue
        } else {
            self.state = State::Relative;
            Control::Reconsume
        }
    }

    fn step_path_or_authority(&mut self, c: Option<char>) -> Control {
        if c == Some('/') {
            self.state = State::Authority;
            Control::Continue
        } else {
            self.state = State::Path;
            Control::Reconsume
        }
    }

    fn step_relative(&mut self, c: Option<char>) -> Control {
        let base = self.base.expect("Relative state requires base URL");
        self.url.scheme = base.scheme().to_owned();
        if c == Some('/') || (self.url.is_special() && c == Some('\\')) {
            self.state = State::RelativeSlash;
            return Control::Continue;
        }
        self.url.copy_authority_from(base);
        self.url.path = path_from_url(base);
        match c {
            Some('?') => self.enter_query(),
            Some('#') => {
                self.url.query = base.query().map(ToOwned::to_owned);
                self.enter_fragment()
            }
            Some(_) => {
                shorten_path(&self.url.scheme, match &mut self.url.path {
                    ParsedPath::List(list) => list,
                    ParsedPath::Opaque(_) => unreachable!("relative base has list path"),
                });
                self.state = State::Path;
                Control::Reconsume
            }
            None => {
                self.url.query = base.query().map(ToOwned::to_owned);
                Control::Done
            }
        }
    }

    fn step_relative_slash(&mut self, c: Option<char>) -> Control {
        let base = self.base.expect("RelativeSlash state requires base URL");
        if self.url.is_special() && matches!(c, Some('/' | '\\')) {
            self.state = State::SpecialAuthorityIgnoreSlashes;
            return Control::Continue;
        }
        if c == Some('/') {
            self.state = State::Authority;
            return Control::Continue;
        }
        self.url.copy_authority_from(base);
        self.url.path = ParsedPath::List(Vec::new());
        self.state = State::Path;
        Control::Reconsume
    }

    fn step_special_authority_slashes(&mut self, c: Option<char>) -> Control {
        self.state = State::SpecialAuthorityIgnoreSlashes;
        if c == Some('/') && self.after_ascii_is(b'/') {
            self.pointer += 1;
            Control::Continue
        } else {
            Control::Reconsume
        }
    }

    fn step_special_authority_ignore(&mut self, c: Option<char>) -> Control {
        if matches!(c, Some('/' | '\\')) {
            Control::Continue
        } else {
            self.state = State::Authority;
            Control::Reconsume
        }
    }

    fn step_authority(&mut self, c: Option<char>) -> Result<Control, ParseError> {
        if c == Some('@') {
            if self.at_sign_seen {
                self.buffer.insert_str(0, "%40");
            }
            self.at_sign_seen = true;
            for ch in mem::take(&mut self.buffer).chars() {
                if ch == ':' && !self.password_token_seen {
                    self.password_token_seen = true;
                    continue;
                }
                let dst = if self.password_token_seen {
                    &mut self.url.password
                } else {
                    &mut self.url.username
                };
                encode_char(dst, ch, USERINFO);
            }
            return Ok(Control::Continue);
        }
        if self.is_authority_end(c) {
            if self.at_sign_seen && self.buffer.is_empty() {
                return Err(ParseError::EmptyHost);
            }
            self.pointer -= self.buffer.len();
            self.buffer.clear();
            self.state = State::Host;
            return Ok(Control::Reconsume);
        }
        if let Some(ch) = c {
            self.buffer.push(ch);
        }
        Ok(Control::Continue)
    }

    fn step_host(&mut self, c: Option<char>) -> Result<Control, ParseError> {
        if c == Some(':') && !self.inside_brackets {
            if self.buffer.is_empty() {
                return Err(ParseError::EmptyHost);
            }
            let host = parse_host(&self.buffer, !self.url.is_special())?;
            self.url.set_parsed_host(host);
            self.buffer.clear();
            self.state = State::Port;
            return Ok(Control::Continue);
        }
        if self.is_authority_end(c) {
            if self.buffer.is_empty() {
                if self.url.is_special() {
                    return Err(ParseError::EmptyHost);
                }
                self.url.clear_host(true);
            } else {
                let host = parse_host(&self.buffer, !self.url.is_special())?;
                self.url.set_parsed_host(host);
                self.buffer.clear();
            }
            self.state = State::PathStart;
            return Ok(Control::Reconsume);
        }
        if let Some(ch) = c {
            if ch == '[' {
                self.inside_brackets = true;
            } else if ch == ']' {
                self.inside_brackets = false;
            }
            self.buffer.push(ch);
        }
        Ok(Control::Continue)
    }

    fn step_port(&mut self, c: Option<char>) -> Result<Control, ParseError> {
        if let Some(ch) = c
            && ch.is_ascii_digit()
        {
            self.buffer.push(ch);
            return Ok(Control::Continue);
        }
        if self.is_authority_end(c) {
            if !self.buffer.is_empty() {
                let port = self.buffer.parse::<u16>().map_err(|_| ParseError::InvalidPort)?;
                self.url.port = (default_port(&self.url.scheme) != Some(port)).then_some(port);
                self.buffer.clear();
            }
            self.state = State::PathStart;
            return Ok(Control::Reconsume);
        }
        Err(ParseError::InvalidPort)
    }

    fn step_file(&mut self, c: Option<char>) -> Control {
        self.url.scheme = String::from("file");
        self.url.clear_host(true);
        if matches!(c, Some('/' | '\\')) {
            self.state = State::FileSlash;
            return Control::Continue;
        }
        if let Some(base) = self.base
            && base.scheme() == "file"
        {
            self.url.copy_host_from(base);
            self.url.path = path_from_url(base);
            return match c {
                Some('?') => self.enter_query(),
                Some('#') => {
                    self.url.query = base.query().map(ToOwned::to_owned);
                    self.enter_fragment()
                }
                Some(_) => {
                    self.url.query = None;
                    if starts_with_windows_drive_letter(self.remaining()) {
                        self.url.path = ParsedPath::List(Vec::new());
                    } else {
                        shorten_path("file", self.url.path_list_mut());
                    }
                    self.state = State::Path;
                    Control::Reconsume
                }
                None => {
                    self.url.query = base.query().map(ToOwned::to_owned);
                    Control::Done
                }
            };
        }
        self.state = State::Path;
        Control::Reconsume
    }

    fn step_file_slash(&mut self, c: Option<char>) -> Control {
        if matches!(c, Some('/' | '\\')) {
            self.state = State::FileHost;
            return Control::Continue;
        }
        if let Some(base) = self.base
            && base.scheme() == "file"
        {
            self.url.copy_host_from(base);
            if !starts_with_windows_drive_letter(self.remaining())
                && let Some(first) = base.first_path_segment()
                && is_normalized_windows_drive_letter(first)
            {
                self.url.path_list_mut().push(first.to_owned());
            }
        }
        self.state = State::Path;
        Control::Reconsume
    }

    fn step_file_host(&mut self, c: Option<char>) -> Result<Control, ParseError> {
        if !matches!(c, None | Some('/' | '\\' | '?' | '#')) {
            if let Some(ch) = c {
                self.buffer.push(ch);
            }
            return Ok(Control::Continue);
        }
        if is_windows_drive_letter(&self.buffer) {
            self.state = State::Path;
            return Ok(Control::Reconsume);
        }
        if self.buffer.is_empty() {
            self.url.clear_host(true);
        } else {
            let host = parse_host(&self.buffer, false)?;
            if matches!(&host, Host::Domain(d) if d == "localhost") {
                self.url.clear_host(true);
            } else {
                self.url.set_parsed_host(host);
            }
            self.buffer.clear();
        }
        self.state = State::PathStart;
        Ok(Control::Reconsume)
    }

    fn step_path_start(&mut self, c: Option<char>) -> Control {
        if self.url.is_special() {
            self.state = State::Path;
            return if matches!(c, Some('/' | '\\')) {
                Control::Continue
            } else {
                Control::Reconsume
            };
        }
        match c {
            Some('?') => self.enter_query(),
            Some('#') => self.enter_fragment(),
            Some('/') => {
                self.state = State::Path;
                Control::Continue
            }
            Some(_) => {
                self.state = State::Path;
                Control::Reconsume
            }
            None => Control::Done,
        }
    }

    fn step_path(&mut self, c: Option<char>) -> Control {
        let is_sep = c == Some('/') || (self.url.is_special() && c == Some('\\'));
        if c.is_none() || is_sep || matches!(c, Some('?' | '#')) {
            let scheme = &self.url.scheme;
            let segments = match &mut self.url.path {
                ParsedPath::List(list) => list,
                ParsedPath::Opaque(_) => unreachable!("path state uses list path"),
            };
            push_path_segment(scheme, segments, &mut self.buffer, is_sep);
            return match c {
                Some('?') => self.enter_query(),
                Some('#') => self.enter_fragment(),
                None => Control::Done,
                Some(_) => Control::Continue,
            };
        }
        if let Some(ch) = c {
            encode_char(&mut self.buffer, ch, PATH);
        }
        Control::Continue
    }

    fn step_opaque_path(&mut self, c: Option<char>) -> Control {
        match c {
            Some('?') => self.enter_query(),
            Some('#') => self.enter_fragment(),
            None => Control::Done,
            Some(' ') => {
                if self.after_ascii_is(b'?') || self.after_ascii_is(b'#') {
                    self.url.opaque_path_mut().push_str("%20");
                } else {
                    self.url.opaque_path_mut().push(' ');
                }
                Control::Continue
            }
            Some(ch) => {
                encode_char(self.url.opaque_path_mut(), ch, CONTROLS);
                Control::Continue
            }
        }
    }

    fn step_query(&mut self, c: Option<char>) -> Control {
        match c {
            Some('#') => self.enter_fragment(),
            None => Control::Done,
            Some(ch) => {
                let set = if self.url.is_special() { SPECIAL_QUERY } else { QUERY };
                encode_char(self.url.query.get_or_insert_with(String::new), ch, set);
                Control::Continue
            }
        }
    }

    fn step_fragment(&mut self, c: Option<char>) -> Control {
        match c {
            None => Control::Done,
            Some(ch) => {
                encode_char(self.url.fragment.get_or_insert_with(String::new), ch, FRAGMENT);
                Control::Continue
            }
        }
    }

    #[inline]
    fn enter_query(&mut self) -> Control {
        self.url.query = Some(String::new());
        self.state = State::Query;
        Control::Continue
    }

    #[inline]
    fn enter_fragment(&mut self) -> Control {
        self.url.fragment = Some(String::new());
        self.state = State::Fragment;
        Control::Continue
    }
}
