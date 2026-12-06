//! MCP stdio wire framing.
//!
//! Two framings are accepted, chosen per message from its first line:
//! - **Newline** (MCP 2025-06-18 stdio): one JSON-RPC message per line, LF or
//!   CRLF terminated.
//! - **Content-Length** (legacy LSP-style): a header block whose first line
//!   starts with `Content-Length:` or `Content-Type:` (ASCII case-insensitive,
//!   optional leading SP/HT), a blank line, then exactly the declared bytes.
//!
//! Each reply is written in the framing its request arrived in.
//!
//! Bounds are enforced while bytes arrive: the reader never asks the source for
//! another chunk once a cap is crossed, so an endless line or header block
//! fails at once instead of waiting for LF or EOF.

use std::fmt;
use std::io::{self, BufRead, Write};

const CONTENT_LENGTH: &[u8] = b"content-length:";
const CONTENT_TYPE: &[u8] = b"content-type:";
/// `usize::MAX` on 64-bit targets has 20 decimal digits.
const MAX_LENGTH_DIGITS: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Framing {
    ContentLength,
    Newline,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Inbound {
    Message { framing: Framing, body: Vec<u8> },
    Eof,
}

/// Every variant is fatal: the next frame boundary cannot be trusted.
#[derive(Debug)]
pub(crate) enum FramingError {
    Truncated(&'static str),
    LineTooLong,
    HeaderTooLarge,
    MissingLength,
    DuplicateLength,
    BadLength,
    BodyTooLarge(usize),
    Io(io::Error),
}

impl fmt::Display for FramingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MCP framing: ")?;
        match self {
            Self::Truncated(what) => write!(f, "truncated input ({what})"),
            Self::LineTooLong => f.write_str("JSON line exceeds the message size limit"),
            Self::HeaderTooLarge => f.write_str("header block exceeds the header size limit"),
            Self::MissingLength => f.write_str("header block has no Content-Length"),
            Self::DuplicateLength => f.write_str("duplicate Content-Length header"),
            Self::BadLength => f.write_str("invalid Content-Length value"),
            Self::BodyTooLarge(len) => {
                write!(f, "Content-Length {len} exceeds the message size limit")
            }
            Self::Io(e) => write!(f, "read error: {e}"),
        }
    }
}

impl std::error::Error for FramingError {}

impl From<io::Error> for FramingError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    /// Largest JSON line content or `Content-Length` body, in bytes.
    pub(crate) max_message: usize,
    /// Largest header block (all header lines, terminators, blank line), in bytes.
    pub(crate) max_header: usize,
}

pub(crate) const DEFAULT_LIMITS: Limits = Limits {
    max_message: 16 * 1024 * 1024,
    max_header: 16 * 1024,
};

/// Largest blank-line buffer kept for reuse; a larger one is released at its LF.
const BLANK_LINE_KEEP: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// At a line start; only SP/HT/CR seen on this line so far.
    Start,
    /// Non-blank bytes seen; not yet known to be a header or a JSON line.
    Classify,
    /// Reading a JSON line to LF.
    Json,
    /// Reading header lines to the blank separator.
    Header,
}

fn is_blank(content: &[u8]) -> bool {
    content.iter().all(|&b| matches!(b, b' ' | b'\t' | b'\r'))
}

fn trim_sp_ht(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|&b| b != b' ' && b != b'\t')
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|&b| b != b' ' && b != b'\t')
        .map_or(start, |p| p + 1);
    &bytes[start..end.max(start)]
}

fn leading_sp_ht(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .position(|&b| b != b' ' && b != b'\t')
        .unwrap_or(bytes.len())
}

/// Line content without its terminator (LF, then at most one CR).
fn strip_terminator(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

fn starts_with_ignore_case(bytes: &[u8], prefix: &[u8]) -> bool {
    bytes.len() >= prefix.len() && bytes[..prefix.len()].eq_ignore_ascii_case(prefix)
}

/// Value of header `name` (lowercase, colon included) in `line`, trimmed of SP/HT.
fn header_value<'a>(line: &'a [u8], name: &[u8]) -> Option<&'a [u8]> {
    let rest = &line[leading_sp_ht(line)..];
    starts_with_ignore_case(rest, name).then(|| trim_sp_ht(&rest[name.len()..]))
}

/// 1-20 ASCII digits that fit `usize`; no sign, no blanks.
fn parse_length(value: &[u8]) -> Result<usize, FramingError> {
    if value.is_empty() || value.len() > MAX_LENGTH_DIGITS || !value.iter().all(u8::is_ascii_digit)
    {
        return Err(FramingError::BadLength);
    }
    value.iter().try_fold(0usize, |acc, &d| {
        acc.checked_mul(10)
            .and_then(|acc| acc.checked_add(usize::from(d - b'0')))
            .ok_or(FramingError::BadLength)
    })
}

/// Classification of the bytes of a first line after its leading SP/HT.
enum Class {
    Header,
    Json,
    Undecided,
}

fn classify(after_ws: &[u8]) -> Class {
    let matches_prefix = |name: &[u8]| {
        let n = after_ws.len().min(name.len());
        after_ws[..n].eq_ignore_ascii_case(&name[..n])
    };
    if starts_with_ignore_case(after_ws, CONTENT_LENGTH)
        || starts_with_ignore_case(after_ws, CONTENT_TYPE)
    {
        Class::Header
    } else if matches_prefix(CONTENT_LENGTH) || matches_prefix(CONTENT_TYPE) {
        Class::Undecided
    } else {
        Class::Json
    }
}

/// Append `bytes` to `line`, never letting its capacity exceed `cap`.
///
/// `Vec`'s own growth doubles, so a line near the cap could reserve about twice
/// the cap. Growth here still doubles (amortised copying) but is clamped to
/// `cap`; callers never append past `cap` bytes.
fn append_capped(line: &mut Vec<u8>, bytes: &[u8], cap: usize) -> Result<(), FramingError> {
    let needed = line.len() + bytes.len();
    if needed > line.capacity() {
        let target = needed.max(line.capacity().saturating_mul(2).max(64).min(cap));
        line.try_reserve_exact(target - line.len())
            .map_err(|e| FramingError::Io(io::Error::other(e)))?;
    }
    line.extend_from_slice(bytes);
    Ok(())
}

/// A finished JSON line (`line` holds its raw bytes including LF).
fn finish_json_line(mut line: Vec<u8>, limits: &Limits) -> Result<Inbound, FramingError> {
    let content_len = strip_terminator(&line).len();
    if content_len > limits.max_message {
        return Err(FramingError::LineTooLong);
    }
    line.truncate(content_len);
    Ok(Inbound::Message {
        framing: Framing::Newline,
        body: line,
    })
}

/// Read the `Content-Length` body after a complete header block.
fn read_body<R: BufRead + ?Sized>(
    r: &mut R,
    length: Option<usize>,
    limits: &Limits,
) -> Result<Inbound, FramingError> {
    let len = length.ok_or(FramingError::MissingLength)?;
    // Cap checked before allocating and before reading any body byte.
    if len > limits.max_message {
        return Err(FramingError::BodyTooLarge(len));
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            FramingError::Truncated("EOF inside Content-Length body")
        } else {
            FramingError::Io(e)
        }
    })?;
    Ok(Inbound::Message {
        framing: Framing::ContentLength,
        body,
    })
}

/// Read one message in whichever framing it arrives in.
///
/// Blank (SP/HT/CR-only) lines between messages are skipped; EOF at a message
/// boundary is `Ok(Inbound::Eof)`. Every error is fatal for the stream.
pub(crate) fn read_message<R: BufRead + ?Sized>(
    r: &mut R,
    limits: &Limits,
) -> Result<Inbound, FramingError> {
    let line_cap = limits.max_message.saturating_add(2);
    // Raw bytes of the current line (terminator included once seen).
    let mut line: Vec<u8> = Vec::new();
    let mut mode = Mode::Start;
    // Header bytes of completed lines of this block.
    let mut header_used = 0usize;
    let mut length: Option<usize> = None;

    loop {
        // Never ask for another chunk once a cap is reached without the line
        // (or block) ending: the next byte would be past it.
        match mode {
            Mode::Start | Mode::Classify | Mode::Json if line.len() >= line_cap => {
                return Err(FramingError::LineTooLong);
            }
            Mode::Header if header_used + line.len() >= limits.max_header => {
                return Err(FramingError::HeaderTooLarge);
            }
            _ => {}
        }

        let buf = match r.fill_buf() {
            Ok(buf) => buf,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(FramingError::Io(e)),
        };
        if buf.is_empty() {
            return match mode {
                Mode::Start => Ok(Inbound::Eof),
                Mode::Classify | Mode::Json => Err(FramingError::Truncated("EOF inside JSON line")),
                Mode::Header => Err(FramingError::Truncated("EOF inside header block")),
            };
        }

        match mode {
            Mode::Start | Mode::Classify => {
                // Byte at a time: at most a few prefix bytes, or whitespace.
                let room = line_cap - line.len();
                let mut used = 0;
                let mut done: Option<Inbound> = None;
                for &b in buf.iter().take(room) {
                    used += 1;
                    append_capped(&mut line, &[b], line_cap)?;
                    if b == b'\n' {
                        if mode == Mode::Start {
                            // Blank separator line: skip it, releasing a large
                            // allocation so the next message does not inherit it.
                            if line.capacity() > BLANK_LINE_KEEP {
                                line = Vec::new();
                            } else {
                                line.clear();
                            }
                            continue;
                        }
                        done = Some(finish_json_line(std::mem::take(&mut line), limits)?);
                        break;
                    }
                    if mode == Mode::Start && matches!(b, b' ' | b'\t' | b'\r') {
                        continue;
                    }
                    mode = Mode::Classify;
                    match classify(&line[leading_sp_ht(&line)..]) {
                        Class::Undecided => {}
                        Class::Json => {
                            mode = Mode::Json;
                            break;
                        }
                        Class::Header => {
                            // Everything consumed for this line is charged to the
                            // header budget from here on.
                            mode = Mode::Header;
                            if line.len() > limits.max_header {
                                return Err(FramingError::HeaderTooLarge);
                            }
                            break;
                        }
                    }
                }
                r.consume(used);
                if let Some(message) = done {
                    return Ok(message);
                }
            }
            Mode::Json => {
                let room = line_cap - line.len();
                let window = &buf[..buf.len().min(room)];
                if let Some(pos) = window.iter().position(|&b| b == b'\n') {
                    append_capped(&mut line, &window[..=pos], line_cap)?;
                    r.consume(pos + 1);
                    return finish_json_line(line, limits);
                }
                let taken = window.len();
                append_capped(&mut line, window, line_cap)?;
                r.consume(taken);
            }
            Mode::Header => {
                let room = limits.max_header - header_used - line.len();
                let window = &buf[..buf.len().min(room)];
                let Some(pos) = window.iter().position(|&b| b == b'\n') else {
                    let taken = window.len();
                    append_capped(&mut line, window, limits.max_header)?;
                    r.consume(taken);
                    continue;
                };
                append_capped(&mut line, &window[..=pos], limits.max_header)?;
                r.consume(pos + 1);
                header_used += line.len();
                let content = strip_terminator(&line);
                if is_blank(content) {
                    // No line allocation stays live while the body is allocated.
                    drop(line);
                    return read_body(r, length, limits);
                }
                if let Some(value) = header_value(content, CONTENT_LENGTH) {
                    if length.is_some() {
                        return Err(FramingError::DuplicateLength);
                    }
                    length = Some(parse_length(value)?);
                }
                // Any other header (including Content-Type) is ignored, never decoded.
                line.clear();
            }
        }
    }
}

/// Write one reply in `framing`: a single `write_all` of the whole frame, then flush.
pub(crate) fn write_message<W: Write + ?Sized>(
    w: &mut W,
    framing: Framing,
    json: &str,
) -> io::Result<()> {
    let mut out = Vec::with_capacity(json.len() + 32);
    match framing {
        Framing::ContentLength => {
            write!(out, "Content-Length: {}\r\n\r\n", json.len())?;
            out.extend_from_slice(json.as_bytes());
        }
        Framing::Newline => {
            if json.as_bytes().contains(&b'\n') {
                return Err(io::Error::other(
                    "MCP framing: newline-framed message contains a raw LF",
                ));
            }
            out.extend_from_slice(json.as_bytes());
            out.push(b'\n');
        }
    }
    w.write_all(&out)?;
    w.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Cursor, Read};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const SMALL: Limits = Limits {
        max_message: 64,
        max_header: 48,
    };

    const WIDE: Limits = Limits {
        max_message: 64,
        max_header: 128,
    };

    /// Returns at most one byte per `read`.
    struct OneByte<R>(R);

    impl<R: Read> Read for OneByte<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = buf.len().min(1);
            self.0.read(&mut buf[..n])
        }
    }

    /// Counts bytes pulled from the source.
    struct Counting<R> {
        inner: R,
        pulled: Arc<AtomicUsize>,
    }

    impl<R: Read> Read for Counting<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.pulled.fetch_add(n, Ordering::SeqCst);
            Ok(n)
        }
    }

    /// Yields `data` once, then panics if asked for more (proves no body byte is read).
    struct NoBody {
        data: Option<Vec<u8>>,
    }

    impl Read for NoBody {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let data = self
                .data
                .take()
                .unwrap_or_else(|| panic!("reader asked for bytes after the header block"));
            assert!(data.len() <= buf.len(), "test buffer too small");
            buf[..data.len()].copy_from_slice(&data);
            Ok(data.len())
        }
    }

    fn read_all(input: &[u8], limits: &Limits) -> Result<Vec<Inbound>, FramingError> {
        let mut r = Cursor::new(input.to_vec());
        collect(&mut r, limits)
    }

    fn read_all_one_byte(input: &[u8], limits: &Limits) -> Result<Vec<Inbound>, FramingError> {
        let mut r = BufReader::with_capacity(1, OneByte(Cursor::new(input.to_vec())));
        collect(&mut r, limits)
    }

    fn collect<R: BufRead>(r: &mut R, limits: &Limits) -> Result<Vec<Inbound>, FramingError> {
        let mut out = Vec::new();
        loop {
            match read_message(r, limits)? {
                Inbound::Eof => return Ok(out),
                message => out.push(message),
            }
        }
    }

    fn nl(body: &str) -> Inbound {
        Inbound::Message {
            framing: Framing::Newline,
            body: body.as_bytes().to_vec(),
        }
    }

    fn cl(body: &str) -> Inbound {
        Inbound::Message {
            framing: Framing::ContentLength,
            body: body.as_bytes().to_vec(),
        }
    }

    /// Both a whole-buffer reader and a one-byte reader give `expected`.
    fn assert_reads(input: &[u8], limits: &Limits, expected: &[Inbound]) {
        let whole = read_all(input, limits).unwrap_or_else(|e| panic!("cursor: {e}"));
        assert_eq!(whole, expected, "cursor read of {input:?}");
        let fragmented =
            read_all_one_byte(input, limits).unwrap_or_else(|e| panic!("one-byte: {e}"));
        assert_eq!(fragmented, expected, "one-byte read of {input:?}");
    }

    fn assert_fails(input: &[u8], limits: &Limits, check: fn(&FramingError) -> bool) {
        for (name, result) in [
            ("cursor", read_all(input, limits)),
            ("one-byte", read_all_one_byte(input, limits)),
        ] {
            match result {
                Err(e) if check(&e) => {}
                other => panic!("{name}: unexpected result for {input:?}: {other:?}"),
            }
        }
    }

    /// `prefix` then `fill` forever; returns the error and the bytes pulled.
    fn endless(prefix: &[u8], fill: u8, limits: &Limits, capacity: usize) -> (FramingError, usize) {
        let pulled = Arc::new(AtomicUsize::new(0));
        let source = Counting {
            inner: Cursor::new(prefix.to_vec()).chain(io::repeat(fill)),
            pulled: pulled.clone(),
        };
        let mut r = BufReader::with_capacity(capacity, source);
        let err = match read_message(&mut r, limits) {
            Err(e) => e,
            Ok(other) => panic!("endless input must fail, got {other:?}"),
        };
        (err, pulled.load(Ordering::SeqCst))
    }

    #[test]
    fn default_limits_are_16_mib_and_16_kib() {
        assert_eq!(DEFAULT_LIMITS.max_message, 16 * 1024 * 1024);
        assert_eq!(DEFAULT_LIMITS.max_header, 16 * 1024);
    }

    #[test]
    fn newline_lf_crlf_and_leading_whitespace() {
        assert_reads(b"{\"a\":1}\n", &SMALL, &[nl("{\"a\":1}")]);
        assert_reads(b"{\"a\":1}\r\n", &SMALL, &[nl("{\"a\":1}")]);
        assert_reads(b" \t{\"a\":1}\n", &SMALL, &[nl(" \t{\"a\":1}")]);
    }

    #[test]
    fn blank_and_whitespace_lines_are_skipped() {
        let input = b"\n\r\n \t\n \r\n{\"a\":1}\n\n\r\n  \n{\"b\":2}\r\n\r\n \t \n";
        assert_reads(input, &SMALL, &[nl("{\"a\":1}"), nl("{\"b\":2}")]);
    }

    #[test]
    fn empty_and_whitespace_only_input_is_eof() {
        assert_reads(b"", &SMALL, &[]);
        assert_reads(b" \t\r", &SMALL, &[]);
        assert_reads(b"\r\n\n  ", &SMALL, &[]);
    }

    #[test]
    fn content_length_basic_and_variants() {
        assert_reads(
            b"Content-Length: 7\r\n\r\n{\"a\":1}",
            &SMALL,
            &[cl("{\"a\":1}")],
        );
        // Lowercase name, no space, LF-only terminators.
        assert_reads(b"content-length:7\n\n{\"a\":1}", &SMALL, &[cl("{\"a\":1}")]);
        // Content-Type before and after the length; unknown header after the first ignored.
        assert_reads(
            b"Content-Type: application/vscode-jsonrpc; charset=utf-8\r\nContent-Length: 2\r\n\r\n{}",
            &WIDE,
            &[cl("{}")],
        );
        assert_reads(
            b"Content-Length: 2\r\nX-Extra: \xff\xfe\r\nCONTENT-TYPE: x\r\n\r\n{}",
            &WIDE,
            &[cl("{}")],
        );
        // Leading SP/HT before the first header and around the value.
        assert_reads(b" \tContent-Length: \t2 \t\r\n\r\n{}", &SMALL, &[cl("{}")]);
    }

    #[test]
    fn trailing_crlf_after_body_is_a_blank_line() {
        assert_reads(
            b"Content-Length: 2\r\n\r\n{}\r\nContent-Length: 2\r\n\r\n[]\r\n",
            &SMALL,
            &[cl("{}"), cl("[]")],
        );
    }

    #[test]
    fn mixed_stream_matches_under_fragmentation() {
        let input = b"Content-Length: 7\r\n\r\n{\"a\":1}{\"b\":2}\nContent-Type: x\r\nContent-Length: 2\r\n\r\n{}\r\n{\"c\":3}\r\n";
        assert_reads(
            input,
            &SMALL,
            &[cl("{\"a\":1}"), nl("{\"b\":2}"), cl("{}"), nl("{\"c\":3}")],
        );
    }

    #[test]
    fn unicode_body_length_counts_bytes() {
        let body = "{\"id\":\"é😀\"}";
        assert_eq!(body.len(), 15);
        let framed = format!("Content-Length: {}\r\n\r\n{body}", body.len());
        assert_reads(framed.as_bytes(), &SMALL, &[cl(body)]);
        assert_reads(format!("{body}\n").as_bytes(), &SMALL, &[nl(body)]);
    }

    #[test]
    fn non_header_first_lines_are_json_lines() {
        assert_reads(b"Hello\n", &SMALL, &[nl("Hello")]);
        assert_reads(b"X-Foo: 1\n", &SMALL, &[nl("X-Foo: 1")]);
        assert_reads(b"Content\n", &SMALL, &[nl("Content")]);
        assert_reads(b"Content-Lengthy\n", &SMALL, &[nl("Content-Lengthy")]);
    }

    #[test]
    fn malformed_lengths_are_fatal() {
        let dup = |e: &FramingError| matches!(e, FramingError::DuplicateLength);
        let bad = |e: &FramingError| matches!(e, FramingError::BadLength);
        assert_fails(
            b"Content-Length: 2\r\nContent-Length: 2\r\n\r\n{}",
            &SMALL,
            dup,
        );
        for value in ["+5", "", "-1", "5x", "5 5", "123456789012345678901"] {
            let input = format!("Content-Length: {value}\r\n\r\n{{}}");
            assert_fails(input.as_bytes(), &SMALL, bad);
        }
        // 20 digits that overflow usize (on 64-bit, 99999999999999999999 > u64::MAX).
        if usize::BITS == 64 {
            assert_fails(b"Content-Length: 99999999999999999999\r\n\r\n", &SMALL, bad);
        }
        assert_eq!(parse_length(b"00000000000000000007").ok(), Some(7));
    }

    #[test]
    fn missing_length_is_fatal() {
        assert_fails(b"Content-Type: x\r\n\r\n{}", &SMALL, |e| {
            matches!(e, FramingError::MissingLength)
        });
    }

    #[test]
    fn body_too_large_reads_no_body_byte() {
        let header = b"Content-Length: 65\r\n\r\n".to_vec();
        let mut r = BufReader::with_capacity(256, NoBody { data: Some(header) });
        match read_message(&mut r, &SMALL) {
            Err(FramingError::BodyTooLarge(65)) => {}
            other => panic!("expected BodyTooLarge(65), got {other:?}"),
        }
    }

    #[test]
    fn message_at_limit_accepted_and_limit_plus_one_rejected() {
        let at = "x".repeat(SMALL.max_message);
        assert_reads(format!("{at}\r\n").as_bytes(), &SMALL, &[nl(&at)]);
        let framed = format!("Content-Length: {}\r\n\r\n{at}", at.len());
        assert_reads(framed.as_bytes(), &SMALL, &[cl(&at)]);
        let over = "x".repeat(SMALL.max_message + 1);
        assert_fails(format!("{over}\n").as_bytes(), &SMALL, |e| {
            matches!(e, FramingError::LineTooLong)
        });
        assert_fails(format!("{over}\r\n").as_bytes(), &SMALL, |e| {
            matches!(e, FramingError::LineTooLong)
        });
        let framed = format!("Content-Length: {}\r\n\r\n{over}", over.len());
        assert_fails(framed.as_bytes(), &SMALL, |e| {
            matches!(e, FramingError::BodyTooLarge(65))
        });
    }

    #[test]
    fn line_buffer_capacity_stays_within_cap() {
        // A line at the limit (+ CRLF) must not reserve more than the line cap,
        // whatever the chunking (Vec doubling alone would reach 2x).
        let limits = Limits {
            max_message: 1000,
            max_header: 48,
        };
        let cap = limits.max_message + 2;
        let at = "x".repeat(limits.max_message);
        let input = format!("{at}\r\n");
        for capacity in [1usize, 7, 100, 999, 4096] {
            let mut r = BufReader::with_capacity(capacity, Cursor::new(input.clone().into_bytes()));
            match read_message(&mut r, &limits) {
                Ok(Inbound::Message { framing, body }) => {
                    assert_eq!(framing, Framing::Newline);
                    assert_eq!(body.len(), limits.max_message);
                    assert!(
                        body.capacity() <= cap,
                        "capacity {} > cap {cap} (chunk {capacity})",
                        body.capacity()
                    );
                }
                other => panic!("chunk {capacity}: {other:?}"),
            }
        }
    }

    #[test]
    fn blank_line_capacity_is_not_retained_by_the_next_message() {
        // A long blank separator line must not leave its allocation behind to
        // become the body buffer of the next (short) JSON line.
        let limits = Limits {
            max_message: 65536,
            max_header: 48,
        };
        let mut input = vec![b' '; 40_000];
        input.extend_from_slice(b"\n{}\n");
        for capacity in [1usize, 4096] {
            let mut r = BufReader::with_capacity(capacity, Cursor::new(input.clone()));
            match read_message(&mut r, &limits) {
                Ok(Inbound::Message { framing, body }) => {
                    assert_eq!(framing, Framing::Newline);
                    assert_eq!(body, b"{}");
                    assert!(
                        body.capacity() <= 4096,
                        "capacity {} > 4096 (chunk {capacity})",
                        body.capacity()
                    );
                }
                other => panic!("chunk {capacity}: {other:?}"),
            }
            assert!(
                matches!(read_message(&mut r, &limits), Ok(Inbound::Eof)),
                "chunk {capacity}: one message only"
            );
        }
    }

    #[test]
    fn header_block_at_limit_accepted_and_limit_plus_one_rejected() {
        // "Content-Length: 2\r\n" (19) + pad line + "\r\n" (2) == max_header exactly.
        let pad = |n: usize| format!("X: {}\r\n", "p".repeat(n));
        let at = format!(
            "Content-Length: 2\r\n{}\r\n{{}}",
            pad(SMALL.max_header - 19 - 2 - 5)
        );
        assert_eq!(at.len() - 2, SMALL.max_header);
        assert_reads(at.as_bytes(), &SMALL, &[cl("{}")]);
        let over = format!(
            "Content-Length: 2\r\n{}\r\n{{}}",
            pad(SMALL.max_header - 19 - 2 - 4)
        );
        assert_fails(over.as_bytes(), &SMALL, |e| {
            matches!(e, FramingError::HeaderTooLarge)
        });
    }

    /// (prefix, endless fill byte, expected error, cap in bytes)
    type EndlessCase = (&'static [u8], u8, fn(&FramingError) -> bool, usize);

    #[test]
    fn endless_inputs_fail_within_cap_plus_buffer() {
        let header = |e: &FramingError| matches!(e, FramingError::HeaderTooLarge);
        let line = |e: &FramingError| matches!(e, FramingError::LineTooLong);
        let cases: [EndlessCase; 4] = [
            (b"Content-Length: ", b'x', header, SMALL.max_header),
            (
                b"Content-Type: a\r\nX-Pad: ",
                b'x',
                header,
                SMALL.max_header,
            ),
            (b"", b'{', line, SMALL.max_message + 2),
            (b"", b' ', line, SMALL.max_message + 2),
        ];
        for capacity in [1usize, 7, 4096] {
            for (prefix, fill, check, cap) in cases {
                let (err, pulled) = endless(prefix, fill, &SMALL, capacity);
                assert!(check(&err), "prefix {prefix:?}: unexpected {err:?}");
                assert!(
                    pulled <= cap + capacity,
                    "prefix {prefix:?} capacity {capacity}: pulled {pulled} > {cap} + {capacity}"
                );
            }
        }
    }

    #[test]
    fn leading_whitespace_before_header_is_charged_to_header_budget() {
        let input = format!(
            "{}Content-Length: 2\r\n\r\n{{}}",
            " ".repeat(SMALL.max_header)
        );
        assert_fails(input.as_bytes(), &SMALL, |e| {
            matches!(e, FramingError::HeaderTooLarge)
        });
    }

    #[test]
    fn eof_inside_a_frame_is_truncated() {
        let truncated = |e: &FramingError| matches!(e, FramingError::Truncated(_));
        assert_fails(b"Content-Length: 2\r\n", &SMALL, truncated);
        assert_fails(b"Content-Length: 2", &SMALL, truncated);
        assert_fails(b"Content-Len", &SMALL, truncated);
        assert_fails(b"Content-Length: 5\r\n\r\n{}", &SMALL, truncated);
        assert_fails(b"{\"a\":1}", &SMALL, truncated);
        assert_fails(b"{\"a\":1}\n{\"b\"", &SMALL, truncated);
    }

    #[test]
    fn error_display_names_the_framing_layer() {
        for e in [
            FramingError::Truncated("x"),
            FramingError::LineTooLong,
            FramingError::HeaderTooLarge,
            FramingError::MissingLength,
            FramingError::DuplicateLength,
            FramingError::BadLength,
            FramingError::BodyTooLarge(9),
            FramingError::Io(io::Error::other("boom")),
        ] {
            assert!(e.to_string().starts_with("MCP framing: "), "{e}");
        }
    }

    #[test]
    fn write_message_bytes_for_both_framings() {
        let json = r#"{"id":"é"}"#;
        let mut out = Vec::new();
        write_message(&mut out, Framing::ContentLength, json).expect("write CL");
        assert_eq!(
            out,
            format!("Content-Length: 11\r\n\r\n{json}").into_bytes()
        );
        let mut out = Vec::new();
        write_message(&mut out, Framing::Newline, json).expect("write NL");
        assert_eq!(out, format!("{json}\n").into_bytes());
    }

    #[test]
    fn write_message_refuses_embedded_lf_in_newline_mode() {
        let mut out = Vec::new();
        let err = write_message(&mut out, Framing::Newline, "{\n}").expect_err("embedded LF");
        assert!(err.to_string().contains("raw LF"), "{err}");
        assert!(out.is_empty());
        write_message(&mut out, Framing::ContentLength, "{\n}").expect("CL allows LF");
    }
}
