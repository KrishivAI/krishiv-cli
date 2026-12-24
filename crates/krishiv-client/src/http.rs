// SPDX-License-Identifier: Apache-2.0
//! The blocking HTTP/1.1 client the platform commands talk to the platform with.
//!
//! One request per connection (`Connection: close`), JSON bodies, a Bearer token. HTTPS checks the
//! server's certificate against the operating system's trust store (`rustls-platform-verifier`,
//! aws-lc-rs as the provider). Plain `http://` is accepted only for a loopback host (a local
//! `krishiv platform init` install); anywhere else it is refused, so a token never crosses a
//! network in clear. No async runtime and no HTTP library: the default binary stays small.

use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, StreamOwned};

/// The largest response a client reads by default (headers and body); the platform's answers are small, except a
/// result page, whose client raises it with [`Client::with_max_response`].
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// A platform address: scheme, host, port and an optional path prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BaseUrl {
    /// `https` when true.
    pub(crate) tls: bool,
    /// The host name or IP literal, without brackets.
    pub(crate) host: String,
    /// The port, the scheme's default when the address has none.
    pub(crate) port: u16,
    /// A path prefix without a trailing slash (empty for none).
    pub(crate) prefix: String,
}

/// A failure to reach the platform or to read its answer.
#[derive(Debug, thiserror::Error)]
pub(crate) enum HttpError {
    /// The address is not `http(s)://host[:port][/prefix]`.
    #[error("`{0}` is not a platform address: {1}")]
    BadUrl(String, &'static str),
    /// `http://` to a host that is not this machine.
    #[error(
        "`http://{0}` would send the token unencrypted; use `https://`, or a loopback host for a local platform"
    )]
    PlainHttp(String),
    /// The connection could not be made.
    #[error("cannot connect to {0}: {1}")]
    Connect(String, #[source] io::Error),
    /// The TLS setup failed (no trust store, a bad server name).
    #[error("TLS: {0}")]
    Tls(String),
    /// Reading or writing the connection failed (including a certificate the trust store refuses).
    #[error("talking to {0}: {1}")]
    Io(String, #[source] io::Error),
    /// A token holds a space or control character, so it cannot be sent in a header.
    #[error("the token holds a space or control character; sign in again")]
    BadToken,
    /// The answer is not HTTP/1.x this client can read.
    #[error("{0} sent a response this client cannot read: {1}")]
    BadResponse(String, String),
}

/// A response: status, headers (names lower-cased) and the whole body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Response {
    /// The status code.
    pub(crate) status: u16,
    /// Header names in lower case, values trimmed, in the order sent.
    pub(crate) headers: Vec<(String, String)>,
    /// The body, de-chunked.
    pub(crate) body: Vec<u8>,
}

impl Response {
    /// The first value of a header, by lower-case name.
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

impl BaseUrl {
    /// Parses `https://host[:port][/prefix]`, `http://...` or a bare `host[:port]` (taken as
    /// `https`). `http://` is refused unless the host is loopback.
    pub(crate) fn parse(text: &str) -> Result<Self, HttpError> {
        let bad = |why| HttpError::BadUrl(text.to_owned(), why);
        // Written into the request line and `Host` header as it is: nothing that could end or split a line.
        if text.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(bad("a space or control character is not allowed"));
        }
        let (tls, rest) = if let Some(rest) = text.strip_prefix("https://") {
            (true, rest)
        } else if let Some(rest) = text.strip_prefix("http://") {
            (false, rest)
        } else if text.contains("://") {
            return Err(bad("only http:// and https:// are supported"));
        } else {
            (true, text)
        };
        let (authority, path) = match rest.find(['/', '?', '#']) {
            Some(i) if rest[i..].starts_with('/') => (&rest[..i], &rest[i..]),
            Some(_) => return Err(bad("a query or fragment is not allowed")),
            None => (rest, ""),
        };
        if path.contains(['?', '#']) {
            return Err(bad("a query or fragment is not allowed"));
        }
        if authority.contains('@') {
            return Err(bad("credentials in the address are not allowed"));
        }
        let (host, port) = split_host_port(authority).ok_or_else(|| bad("bad host or port"))?;
        if host.is_empty() {
            return Err(bad("no host"));
        }
        let port = port.unwrap_or(if tls { 443 } else { 80 });
        if !tls && !is_loopback(&host) {
            return Err(HttpError::PlainHttp(authority.to_owned()));
        }
        Ok(Self {
            tls,
            host,
            port,
            prefix: path.trim_end_matches('/').to_owned(),
        })
    }

    /// `host:port` as written in a `Host` header and in messages (IPv6 in brackets).
    pub(crate) fn authority(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        if self.port == if self.tls { 443 } else { 80 } {
            host
        } else {
            format!("{host}:{}", self.port)
        }
    }

    /// Whether both are the address of one platform.
    pub(crate) fn is_same(&self, other: &Self) -> bool {
        self.host.eq_ignore_ascii_case(&other.host)
            && (self.tls, self.port, &self.prefix) == (other.tls, other.port, &other.prefix)
    }

    /// The address as text, e.g. `https://example.com:8443/base`.
    pub(crate) fn to_url(&self) -> String {
        let scheme = if self.tls { "https" } else { "http" };
        format!("{scheme}://{}{}", self.authority(), self.prefix)
    }
}

/// Splits `host[:port]` or `[v6][:port]`; `None` on a malformed port or bracket.
fn split_host_port(authority: &str) -> Option<(String, Option<u16>)> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        let port = match after {
            "" => None,
            p => Some(p.strip_prefix(':')?.parse().ok()?),
        };
        return Some((host.to_owned(), port));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => {
            Some((host.to_owned(), Some(port.parse().ok()?)))
        }
        Some(_) => None,
        None => Some((authority.to_owned(), None)),
    }
}

/// True for `localhost`, `*.localhost` and loopback IP literals.
pub(crate) fn is_loopback(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    lower == "localhost"
        || lower.ends_with(".localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// The client: a base address, a timeout and the TLS setup.
#[derive(Clone)]
pub(crate) struct Client {
    base: BaseUrl,
    timeout: Duration,
    tls: Option<Arc<ClientConfig>>,
    /// The largest response read, headers and body.
    max_response: usize,
}

impl Client {
    /// A client for `base` checking certificates against the platform trust store.
    pub(crate) fn new(base: BaseUrl, timeout: Duration) -> Result<Self, HttpError> {
        Self::with_extra_roots(base, timeout, Vec::new())
    }

    /// As [`Client::new`], also trusting `extra_roots` (tests use a self-signed root).
    pub(crate) fn with_extra_roots(
        base: BaseUrl,
        timeout: Duration,
        extra_roots: Vec<CertificateDer<'static>>,
    ) -> Result<Self, HttpError> {
        let tls = if base.tls {
            let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
            let verifier = rustls_platform_verifier::Verifier::new_with_extra_roots(
                extra_roots,
                Arc::clone(&provider),
            )
            .map_err(|e| HttpError::Tls(e.to_string()))?;
            let config = ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|e| HttpError::Tls(e.to_string()))?
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(verifier))
                .with_no_client_auth();
            Some(Arc::new(config))
        } else {
            None
        };
        Ok(Self {
            base,
            timeout,
            tls,
            max_response: MAX_RESPONSE_BYTES,
        })
    }

    /// The address this client talks to.
    pub(crate) fn base(&self) -> &BaseUrl {
        &self.base
    }

    /// The same client with another per-request timeout (for a long poll).
    #[must_use]
    pub(crate) fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The same client reading responses of up to `bytes` (headers and body).
    #[must_use]
    pub(crate) fn with_max_response(mut self, bytes: usize) -> Self {
        self.max_response = bytes;
        self
    }

    /// Sends `method path` (path from the API root, e.g. `/api/v1/me`) with an optional Bearer
    /// token and JSON body, and reads the whole answer.
    pub(crate) fn send(
        &self,
        method: &str,
        path: &str,
        bearer: Option<&str>,
        json: Option<&[u8]>,
    ) -> Result<Response, HttpError> {
        self.send_full(
            method,
            path,
            bearer,
            json.map(|b| ("application/json", b)),
            &[],
        )
    }

    /// [`Client::send`] with extra request headers (names and values from this crate, never from a server).
    pub(crate) fn send_with(
        &self,
        method: &str,
        path: &str,
        bearer: Option<&str>,
        json: Option<&[u8]>,
        headers: &[(&str, &str)],
    ) -> Result<Response, HttpError> {
        self.send_full(
            method,
            path,
            bearer,
            json.map(|b| ("application/json", b)),
            headers,
        )
    }

    /// As [`Client::send`], with a body of any media type.
    pub(crate) fn send_body(
        &self,
        method: &str,
        path: &str,
        bearer: Option<&str>,
        body: Option<(&str, &[u8])>,
    ) -> Result<Response, HttpError> {
        self.send_full(method, path, bearer, body, &[])
    }

    fn send_full(
        &self,
        method: &str,
        path: &str,
        bearer: Option<&str>,
        body: Option<(&str, &[u8])>,
        headers: &[(&str, &str)],
    ) -> Result<Response, HttpError> {
        let authority = self.base.authority();
        let mut head = format!(
            "{method} {}{path} HTTP/1.1\r\nHost: {authority}\r\nUser-Agent: krishiv-cli/{}\r\n\
             Accept: application/json\r\nConnection: close\r\n",
            self.base.prefix,
            env!("CARGO_PKG_VERSION"),
        );
        if let Some(token) = bearer {
            if token.is_empty() || token.chars().any(|c| c.is_control() || c.is_whitespace()) {
                return Err(HttpError::BadToken);
            }
            head.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
        for (name, value) in headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        if let Some((media_type, _)) = body {
            head.push_str(&format!("Content-Type: {media_type}\r\n"));
        }
        let has_body = body.is_some();
        let body = body.map(|(_, bytes)| bytes).unwrap_or_default();
        if has_body || matches!(method, "POST" | "PUT" | "PATCH") {
            head.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        head.push_str("\r\n");
        let mut request = head.into_bytes();
        request.extend_from_slice(body);

        let tcp = self.connect()?;
        let io_err = |e| HttpError::Io(authority.clone(), e);
        let raw = match &self.tls {
            Some(config) => {
                let name = ServerName::try_from(self.base.host.clone())
                    .map_err(|e| HttpError::Tls(e.to_string()))?;
                let conn = ClientConnection::new(Arc::clone(config), name)
                    .map_err(|e| HttpError::Tls(e.to_string()))?;
                exchange(StreamOwned::new(conn, tcp), &request, self.max_response)
                    .map_err(io_err)?
            }
            None => exchange(tcp, &request, self.max_response).map_err(io_err)?,
        };
        parse_response(&raw).map_err(|why| HttpError::BadResponse(authority.clone(), why))
    }

    fn connect(&self) -> Result<TcpStream, HttpError> {
        let authority = self.base.authority();
        let fail = |e| HttpError::Connect(authority.clone(), e);
        let addrs = (self.base.host.as_str(), self.base.port)
            .to_socket_addrs()
            .map_err(fail)?;
        self.connect_to(addrs)
    }

    /// Connects to the first of `addrs` that answers. Without TLS only loopback addresses are tried: the
    /// name check in [`BaseUrl::parse`] is the early error, and this is the rule, since a name such as
    /// `x.localhost` may be resolved by a DNS server to a remote machine.
    fn connect_to(&self, addrs: impl Iterator<Item = SocketAddr>) -> Result<TcpStream, HttpError> {
        let authority = self.base.authority();
        let fail = |e| HttpError::Connect(authority.clone(), e);
        let mut last = io::Error::new(
            io::ErrorKind::NotFound,
            "the host name resolved to no address",
        );
        for addr in addrs {
            if !self.base.tls && !addr.ip().is_loopback() {
                last = io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "the name resolved to {}, not this machine; plain http:// goes only to a loopback address",
                        addr.ip()
                    ),
                );
                continue;
            }
            match TcpStream::connect_timeout(&addr, self.timeout) {
                Ok(tcp) => {
                    tcp.set_read_timeout(Some(self.timeout)).map_err(fail)?;
                    tcp.set_write_timeout(Some(self.timeout)).map_err(fail)?;
                    return Ok(tcp);
                }
                Err(e) => last = e,
            }
        }
        Err(fail(last))
    }
}

/// Writes the request and reads the answer, at most `max` bytes: up to the end its framing gives
/// (`Content-Length` or the last chunk), so a server that keeps the connection open costs nothing, else until
/// the server closes.
fn exchange(mut stream: impl Read + Write, request: &[u8], max: usize) -> io::Result<Vec<u8>> {
    stream.write_all(request)?;
    stream.flush()?;
    let mut raw = Vec::new();
    let mut chunk = [0_u8; 16 * 1024];
    let mut scan = Scan::default();
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
                if raw.len() > max {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("the response is larger than {max} bytes"),
                    ));
                }
                if scan.framing(&raw) == Framing::Whole {
                    break;
                }
            }
            // A TLS peer that closes without close_notify: accepted only when the framing shows the
            // answer whole (it is not, or the loop would have ended); a body that runs to the end of the
            // connection could have been cut by an attacker, so it is an error.
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(raw)
}

/// Whether the bytes read so far hold the whole answer.
#[derive(Debug, PartialEq, Eq)]
enum Framing {
    /// The headers, and the body their framing announces, have arrived.
    Whole,
    /// More is to come, or the body runs to the end of the connection.
    Open,
}

/// What the scan of the bytes read so far knows; each call looks only at the bytes that are new, so the
/// whole read is linear in the answer's size.
#[derive(Debug, Default)]
struct Scan {
    /// Where the next head starts (past any interim 1xx heads).
    head_start: usize,
    /// How far the search for the end of that head got.
    searched: usize,
    /// Set once the final head is read.
    body: Option<Body>,
}

#[derive(Debug)]
enum Body {
    /// No body (204, 304), or the last chunk was read.
    Done,
    /// `Content-Length`: the offset in the buffer where the body ends.
    EndsAt(usize),
    /// Chunked: the offset of the next chunk-size line.
    Chunk(usize),
    /// Runs to the end of the connection (or the framing is malformed: the parse reports it).
    ToClose,
}

impl Scan {
    fn framing(&mut self, raw: &[u8]) -> Framing {
        while self.body.is_none() {
            let from = self.searched.max(self.head_start);
            let Some(pos) = raw[from..].windows(4).position(|w| w == b"\r\n\r\n") else {
                self.searched = raw.len().saturating_sub(3).max(self.head_start);
                return Framing::Open;
            };
            let end = from + pos;
            if is_interim(&raw[self.head_start..end]) {
                // An interim answer (e.g. 103 Early Hints): the final one follows.
                self.head_start = end + 4;
                self.searched = end + 4;
                continue;
            }
            let head = String::from_utf8_lossy(&raw[self.head_start..end]).to_ascii_lowercase();
            let status = head
                .split("\r\n")
                .next()
                .and_then(|line| line.split(' ').nth(1))
                .unwrap_or_default();
            let value = |name: &str| {
                head.split("\r\n")
                    .skip(1)
                    .find_map(|l| l.split_once(':').filter(|(n, _)| n.trim() == name))
                    .map(|(_, v)| v.trim().to_owned())
            };
            self.body = Some(if status == "204" || status == "304" {
                Body::Done
            } else if value("transfer-encoding").is_some_and(|v| v == "chunked") {
                Body::Chunk(end + 4)
            } else {
                match value("content-length").and_then(|v| v.parse::<usize>().ok()) {
                    Some(len) => (end + 4)
                        .checked_add(len)
                        .map_or(Body::ToClose, Body::EndsAt),
                    None => Body::ToClose,
                }
            });
        }
        loop {
            match self.body {
                Some(Body::Done) => return Framing::Whole,
                Some(Body::EndsAt(at)) if raw.len() >= at => return Framing::Whole,
                Some(Body::Chunk(at)) => match next_chunk(&raw[at..]) {
                    Chunk::Last => self.body = Some(Body::Done),
                    Chunk::Next(len) => self.body = Some(Body::Chunk(at + len)),
                    Chunk::Partial => return Framing::Open,
                    Chunk::Bad => self.body = Some(Body::ToClose),
                },
                _ => return Framing::Open,
            }
        }
    }
}

/// The longest chunk-size line (hex size and extensions) accepted.
const MAX_CHUNK_SIZE_LINE: usize = 256;

/// One step of a chunked body scan.
enum Chunk {
    /// The zero-length chunk.
    Last,
    /// A whole chunk of this many bytes (size line, data and CRLF).
    Next(usize),
    /// More bytes are needed.
    Partial,
    /// Malformed.
    Bad,
}

fn next_chunk(rest: &[u8]) -> Chunk {
    let Some(eol) = rest.windows(2).position(|w| w == b"\r\n") else {
        // A size line that never ends would be searched again on every read; refuse a long one. A last CR
        // (its LF not yet read) is not part of the line, so the rule does not depend on where a read ends.
        let line = rest.strip_suffix(b"\r").unwrap_or(rest);
        return if line.len() > MAX_CHUNK_SIZE_LINE {
            Chunk::Bad
        } else {
            Chunk::Partial
        };
    };
    if eol > MAX_CHUNK_SIZE_LINE {
        return Chunk::Bad;
    }
    let Ok(line) = std::str::from_utf8(&rest[..eol]) else {
        return Chunk::Bad;
    };
    let Ok(size) = usize::from_str_radix(line.split(';').next().unwrap_or_default().trim(), 16)
    else {
        return Chunk::Bad;
    };
    if size == 0 {
        return Chunk::Last;
    }
    let Some(end) = size.checked_add(eol + 4) else {
        return Chunk::Bad;
    };
    match rest.get(end - 2..end) {
        None => Chunk::Partial,
        Some(b"\r\n") => Chunk::Next(end),
        Some(_) => Chunk::Bad,
    }
}

/// Whether a head (the bytes before its blank line) is an interim 1xx answer: the status code on its
/// first line starts with `1`. `Scan` and `final_answer` both use this one rule.
fn is_interim(head: &[u8]) -> bool {
    head.split(|&b| b == b'\r')
        .next()
        .and_then(|line| line.split(|&b| b == b' ').nth(1))
        .is_some_and(|code| code.first() == Some(&b'1'))
}

/// Skips interim 1xx answers: the final answer's bytes.
fn final_answer(mut raw: &[u8]) -> &[u8] {
    while let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
        if !is_interim(&raw[..end]) {
            break;
        }
        raw = &raw[end + 4..];
    }
    raw
}

/// Parses an answer. The reason of an error quotes the server's text (status line, header, a length or chunk
/// size), so it is cleaned of control and bidirectional characters before it can reach a terminal.
fn parse_response(raw: &[u8]) -> Result<Response, String> {
    parse_answer(raw).map_err(|why| crate::api::clean(&why))
}

/// Parses a whole HTTP/1.x response; the body framed by `Content-Length`, chunked encoding or
/// the end of the connection.
fn parse_answer(raw: &[u8]) -> Result<Response, String> {
    let raw = final_answer(raw);
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "no end of headers".to_owned())?;
    let head = std::str::from_utf8(&raw[..end]).map_err(|_| "headers are not UTF-8".to_owned())?;
    let rest = &raw[end + 4..];
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let mut parts = status_line.splitn(3, ' ');
    let version = parts.next().unwrap_or_default();
    if !version.starts_with("HTTP/1.") {
        return Err(format!("status line `{status_line}`"));
    }
    let status = parts
        .next()
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|s| (100..=999).contains(s))
        .ok_or_else(|| format!("status line `{status_line}`"))?;
    let mut headers = Vec::new();
    for line in lines {
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| format!("header line `{line}`"))?;
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
    }
    let find = |n: &str| {
        headers
            .iter()
            .find(|(h, _)| h == n)
            .map(|(_, v)| v.as_str())
    };
    let body = if find("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        dechunk(rest)?
    } else if let Some(len) = find("content-length") {
        let len: usize = len.parse().map_err(|_| format!("Content-Length `{len}`"))?;
        if rest.len() < len {
            return Err(format!(
                "the body ended after {} of {len} bytes",
                rest.len()
            ));
        }
        rest[..len].to_vec()
    } else {
        rest.to_vec()
    };
    Ok(Response {
        status,
        headers,
        body,
    })
}

/// Decodes a chunked body; the final zero-length chunk is required.
fn dechunk(mut rest: &[u8]) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    loop {
        let eol = rest
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| "a chunk size line has no end".to_owned())?;
        // The scan's limit, so the parse refuses what the scan refused.
        if eol > MAX_CHUNK_SIZE_LINE {
            return Err(format!(
                "a chunk size line is longer than {MAX_CHUNK_SIZE_LINE} bytes"
            ));
        }
        let line =
            std::str::from_utf8(&rest[..eol]).map_err(|_| "a chunk size is not text".to_owned())?;
        let size_text = line.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| format!("chunk size `{size_text}`"))?;
        rest = &rest[eol + 2..];
        if size == 0 {
            return Ok(body);
        }
        let end = size
            .checked_add(2)
            .ok_or_else(|| format!("chunk size `{size_text}`"))?;
        if rest.len() < end || &rest[size..end] != b"\r\n" {
            return Err("a chunk ended early".to_owned());
        }
        body.extend_from_slice(&rest[..size]);
        rest = &rest[end..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    /// Serves `answer` once on a loopback port; returns the port and a handle giving the request.
    fn serve_once(answer: &'static [u8]) -> (u16, thread::JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let request = read_request(&mut s);
            s.write_all(answer).unwrap();
            request
        });
        (port, handle)
    }

    fn read_request(s: &mut impl Read) -> Vec<u8> {
        let mut got = Vec::new();
        let mut b = [0_u8; 4096];
        loop {
            // A refused TLS handshake ends the request: the client hung up.
            let Ok(n) = s.read(&mut b) else { return got };
            got.extend_from_slice(&b[..n]);
            if let Some(end) = got.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&got[..end]).to_ascii_lowercase();
                let len = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .map_or(0, |v| v.trim().parse::<usize>().unwrap());
                if got.len() >= end + 4 + len {
                    return got;
                }
            }
            if n == 0 {
                return got;
            }
        }
    }

    #[test]
    fn addresses_parse_and_plain_http_is_loopback_only() {
        let u = BaseUrl::parse("https://p.example.com:8443/base/").unwrap();
        assert_eq!(
            u,
            BaseUrl {
                tls: true,
                host: "p.example.com".into(),
                port: 8443,
                prefix: "/base".into()
            }
        );
        assert_eq!(u.to_url(), "https://p.example.com:8443/base");
        let bare = BaseUrl::parse("p.example.com").unwrap();
        assert_eq!(
            (bare.tls, bare.port, bare.to_url().as_str()),
            (true, 443, "https://p.example.com")
        );
        let local = BaseUrl::parse("http://localhost:8470").unwrap();
        assert_eq!((local.tls, local.port), (false, 8470));
        let v6 = BaseUrl::parse("http://[::1]:9").unwrap();
        assert_eq!(
            (v6.host.as_str(), v6.authority().as_str()),
            ("::1", "[::1]:9")
        );
        assert!(BaseUrl::parse("http://127.0.0.2").is_ok());
        assert!(matches!(
            BaseUrl::parse("http://p.example.com"),
            Err(HttpError::PlainHttp(_))
        ));
        for bad in [
            "ftp://x",
            "https://",
            "https://u:p@x",
            "https://x:port",
            "https://x?q=1",
            "https://[::1",
        ] {
            assert!(
                matches!(BaseUrl::parse(bad), Err(HttpError::BadUrl(..))),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_post_carries_token_and_json_and_reads_content_length() {
        let (port, server) =
            serve_once(b"HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: 7\r\n\r\n{\"a\":1}extra");
        let base = BaseUrl::parse(&format!("http://127.0.0.1:{port}/p")).unwrap();
        let client = Client::new(base, Duration::from_secs(5)).unwrap();
        let r = client
            .send("POST", "/api/v1/x", Some("kcli_t"), Some(b"{\"k\":2}"))
            .unwrap();
        assert_eq!(r.status, 201);
        assert_eq!(r.body, b"{\"a\":1}");
        assert_eq!(r.header("content-type"), Some("application/json"));
        let req = String::from_utf8(server.join().unwrap()).unwrap();
        assert!(req.starts_with("POST /p/api/v1/x HTTP/1.1\r\n"), "{req}");
        assert!(
            req.contains(&format!("Host: 127.0.0.1:{port}\r\n")),
            "{req}"
        );
        assert!(req.contains("Authorization: Bearer kcli_t\r\n"), "{req}");
        assert!(req.contains("Content-Length: 7\r\n"), "{req}");
        assert!(req.ends_with("\r\n\r\n{\"k\":2}"), "{req}");
    }

    #[test]
    fn one_interim_rule_looks_at_the_status_line_only() {
        assert!(is_interim(b"HTTP/1.1 103 Early Hints\r\nLink: </a>"));
        assert!(!is_interim(b"HTTP/1.1 200 OK\r\nX: 1"));
        // No space on the status line: the next header's tokens are not read as a status.
        assert!(!is_interim(b"HTTP/1.1\r\nX 1"));
        assert_eq!(
            final_answer(b"HTTP/1.1\r\nX 1\r\n\r\nbody"),
            b"HTTP/1.1\r\nX 1\r\n\r\nbody"
        );
    }

    #[test]
    fn a_chunk_size_line_that_never_ends_is_refused() {
        assert!(matches!(next_chunk(b"4\r\nWiki\r\n"), Chunk::Next(9)));
        assert!(matches!(next_chunk(b"4;ext"), Chunk::Partial));
        let long = vec![b'0'; MAX_CHUNK_SIZE_LINE + 1];
        assert!(matches!(next_chunk(&long), Chunk::Bad));
        let mut ended = long.clone();
        ended.extend_from_slice(b"\r\n");
        assert!(matches!(next_chunk(&ended), Chunk::Bad));
        assert!(dechunk(&ended).unwrap_err().contains("longer than"));
        // A line at the cap is the same whether its CRLF arrives in one read or split after the CR.
        let mut at_cap = vec![b'0'; MAX_CHUNK_SIZE_LINE - 1];
        at_cap.push(b'4');
        let mut cr_only = at_cap.clone();
        cr_only.push(b'\r');
        assert!(matches!(next_chunk(&cr_only), Chunk::Partial));
        at_cap.extend_from_slice(b"\r\nWiki\r\n");
        assert!(matches!(next_chunk(&at_cap), Chunk::Next(_)));
        assert_eq!(
            dechunk(&[at_cap.as_slice(), b"0\r\n\r\n"].concat()).unwrap(),
            b"Wiki"
        );
        let mut over = long;
        over.push(b'\r');
        assert!(matches!(next_chunk(&over), Chunk::Bad));
    }

    #[test]
    fn chunked_and_close_delimited_bodies_are_read() {
        let (port, _s) = serve_once(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4;x=y\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n",
        );
        let client = Client::new(
            BaseUrl::parse(&format!("http://localhost:{port}")).unwrap(),
            Duration::from_secs(5),
        )
        .unwrap();
        let r = client.send("GET", "/", None, None).unwrap();
        assert_eq!(r.body, b"Wikipedia");
        let (port, server) = serve_once(b"HTTP/1.0 404 Not Found\r\n\r\nno such");
        let client = Client::new(
            BaseUrl::parse(&format!("http://127.0.0.1:{port}")).unwrap(),
            Duration::from_secs(5),
        )
        .unwrap();
        let r = client.send("DELETE", "/x", None, None).unwrap();
        assert_eq!((r.status, r.body.as_slice()), (404, b"no such".as_slice()));
        let req = String::from_utf8(server.join().unwrap()).unwrap();
        assert!(!req.contains("Content-Length"), "{req}");
    }

    #[test]
    fn malformed_and_truncated_answers_are_errors() {
        for raw in [
            b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nshort".as_slice(),
            b"SPDY/3 200 OK\r\n\r\n",
            b"HTTP/1.1 abc OK\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nno colon\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nContent-Length: x\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nab",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab",
            b"HTTP/1.1 200 OK",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\nab",
        ] {
            assert!(
                parse_response(raw).is_err(),
                "{}",
                String::from_utf8_lossy(raw)
            );
        }
        // The server's text in the reason reaches stderr: no escape sequence, bare CR/LF or direction override.
        for (raw, quoted) in [
            (
                b"HTTP/1.1 abc\x1b]0;x\x07\x1b[2J OK\r\n\r\n".as_slice(),
                "abc]0;x[2J",
            ),
            (
                b"HTTP/1.1 200 OK\r\nbad\x1b[31m\rline\nhere\r\n\r\n",
                "bad[31mlinehere",
            ),
            (
                b"HTTP/1.1 200 OK\r\nContent-Length: 1\x1b[2J\r\n\r\n",
                "1[2J",
            ),
            (
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nz\u{202E}\x1b\r\n".as_bytes(),
                "`z`",
            ),
        ] {
            let why = parse_response(raw).unwrap_err();
            assert!(why.contains(quoted), "{why:?} quotes {quoted:?}");
            assert!(
                !why.chars()
                    .any(|c| c.is_control() || matches!(c, '\u{202A}'..='\u{202E}')),
                "{why:?}"
            );
        }
    }

    #[test]
    fn plain_http_connects_only_to_a_loopback_address() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let client = Client::new(
            BaseUrl::parse(&format!("http://platform.localhost:{port}")).unwrap(),
            Duration::from_secs(2),
        )
        .unwrap();
        // A resolver that answers the name with a remote address: refused before any connection.
        let remote: SocketAddr = format!("192.0.2.1:{port}").parse().unwrap();
        let err = client.connect_to([remote].into_iter()).unwrap_err();
        assert!(
            matches!(&err, HttpError::Connect(_, e) if e.kind() == io::ErrorKind::PermissionDenied),
            "{err}"
        );
        // The same name answered with loopback first and a remote address after: the loopback one is used.
        let local: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        assert!(client.connect_to([remote, local].into_iter()).is_ok());
    }

    #[test]
    fn spaces_and_control_characters_are_refused_before_sending() {
        for text in [
            "http://localhost:1/a b",
            "https://ex\r\nample.com",
            "localhost\t",
        ] {
            assert!(BaseUrl::parse(text).is_err(), "{text:?}");
        }
        let client = Client::new(
            BaseUrl::parse("http://127.0.0.1:1").unwrap(),
            Duration::from_secs(1),
        )
        .unwrap();
        for token in ["a b", "a\r\nX-Evil: 1", ""] {
            assert!(
                matches!(
                    client.send("GET", "/", Some(token), None),
                    Err(HttpError::BadToken)
                ),
                "{token:?}"
            );
        }
    }

    fn framing(raw: &[u8]) -> Framing {
        Scan::default().framing(raw)
    }

    #[test]
    fn the_scan_is_incremental_and_skips_interim_answers() {
        let answer: &[u8] = b"HTTP/1.1 103 Early Hints\r\nLink: </a>\r\n\r\nHTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n3;x=1\r\ncde\r\n0\r\n\r\n";
        // Fed one byte at a time: Open until the last chunk's size line is complete.
        let mut scan = Scan::default();
        let last = answer.len() - 2;
        for n in 1..=answer.len() {
            let want = if n >= last {
                Framing::Whole
            } else {
                Framing::Open
            };
            assert_eq!(scan.framing(&answer[..n]), want, "after {n} bytes");
        }
        let resp = parse_response(answer).unwrap();
        assert_eq!((resp.status, resp.body.as_slice()), (200, &b"abcde"[..]));
        // Content-Length after an interim head, fed in two parts.
        let answer: &[u8] =
            b"HTTP/1.1 103 Early Hints\r\n\r\nHTTP/1.1 201 Created\r\nContent-Length: 2\r\n\r\nok";
        let mut scan = Scan::default();
        assert_eq!(scan.framing(&answer[..20]), Framing::Open);
        assert_eq!(scan.framing(&answer[..answer.len() - 1]), Framing::Open);
        assert_eq!(scan.framing(answer), Framing::Whole);
        assert_eq!(parse_response(answer).unwrap().status, 201);
        // A malformed chunk is left to the parse (it runs to the close).
        assert_eq!(
            framing(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n"),
            Framing::Open
        );
        assert_eq!(
            framing(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nabXY0\r\n\r\n"),
            Framing::Open
        );
    }

    #[test]
    fn the_read_stops_at_the_framed_end() {
        assert_eq!(
            framing(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nab"),
            Framing::Whole
        );
        assert_eq!(
            framing(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nab"),
            Framing::Open
        );
        assert_eq!(framing(b"HTTP/1.1 200 OK\r\n\r\nab"), Framing::Open);
        assert_eq!(
            framing(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n0\r\n\r\n"),
            Framing::Whole
        );
        assert_eq!(framing(b"HTTP/1.1 204 No Content\r\n\r\n"), Framing::Whole);
        // A server that answers and keeps the connection open: the answer is read without waiting for the close.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let server = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            read_request(&mut s);
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .unwrap();
            let _ = done_rx.recv_timeout(Duration::from_secs(10));
        });
        let client = Client::new(
            BaseUrl::parse(&format!("http://127.0.0.1:{port}")).unwrap(),
            Duration::from_secs(5),
        )
        .unwrap();
        let start = std::time::Instant::now();
        let r = client.send("GET", "/", None, None).unwrap();
        assert_eq!(r.body, b"ok");
        assert!(start.elapsed() < Duration::from_secs(4));
        done_tx.send(()).unwrap();
        server.join().unwrap();
    }

    #[test]
    fn nothing_listening_is_a_connect_error() {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let client = Client::new(
            BaseUrl::parse(&format!("http://127.0.0.1:{port}")).unwrap(),
            Duration::from_secs(2),
        )
        .unwrap();
        let err = client.send("GET", "/", None, None).unwrap_err();
        assert!(matches!(err, HttpError::Connect(..)), "{err}");
    }

    /// A TLS server for `localhost` whose certificate the client trusts only through
    /// `extra_roots`: the platform trust store alone refuses it.
    fn serve_tls_once(answer: &'static [u8]) -> (u16, CertificateDer<'static>) {
        let made = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
        let cert = made.cert.der().clone();
        let key =
            rustls::pki_types::PrivateKeyDer::try_from(made.signing_key.serialize_der()).unwrap();
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.clone()], key)
        .unwrap();
        let config = Arc::new(config);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for stream in listener.incoming().take(2) {
                let Ok(tcp) = stream else { continue };
                let conn = rustls::ServerConnection::new(Arc::clone(&config)).unwrap();
                let mut tls = StreamOwned::new(conn, tcp);
                let _ = read_request(&mut tls);
                let _ = tls.write_all(answer);
                tls.conn.send_close_notify();
                let _ = tls.flush();
            }
        });
        (port, cert)
    }

    #[test]
    fn https_checks_the_certificate() {
        let (port, cert) = serve_tls_once(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        let base = BaseUrl::parse(&format!("https://localhost:{port}")).unwrap();
        let untrusting = Client::new(base.clone(), Duration::from_secs(5)).unwrap();
        let err = untrusting.send("GET", "/", None, None).unwrap_err();
        assert!(matches!(err, HttpError::Io(..)), "{err}");
        let trusting = Client::with_extra_roots(base, Duration::from_secs(5), vec![cert]).unwrap();
        let r = trusting.send("GET", "/", None, None).unwrap();
        assert_eq!((r.status, r.body.as_slice()), (200, b"ok".as_slice()));
    }
}
