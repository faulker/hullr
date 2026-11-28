//! Just enough HTTP/1.1 for the Docker Engine API: request heads, bodies
//! (`Content-Length` or chunked), fixed and chunked responses, and the
//! hijack (`101 UPGRADED`) used by attach and exec.

use std::io;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Largest request head accepted.
const MAX_HEAD: usize = 64 << 10;
/// Largest body read into memory (JSON bodies); `/build` streams to disk.
pub const MAX_BODY: u64 = 16 << 20;

/// The Docker API version hullr reports and implements.
pub const API_VERSION: &str = "1.43";
pub const MIN_API_VERSION: &str = "1.24";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    pub method: String,
    /// Path without the `/vX.Y` prefix or query string, percent-decoded.
    pub path: String,
    pub query: Vec<(String, String)>,
    /// Header names are lowercased.
    pub headers: Vec<(String, String)>,
    /// HTTP/1.0 requests close the connection by default.
    pub http10: bool,
}

impl Head {
    /// First value of a header (name is case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers.iter().find(|(k, _)| *k == name).map(|(_, v)| v.as_str())
    }

    /// First value of a query parameter.
    pub fn q(&self, key: &str) -> Option<&str> {
        self.query.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    /// Every value of a repeatable query parameter (e.g. `t` on `/build`).
    pub fn q_all(&self, key: &str) -> Vec<&str> {
        self.query.iter().filter(|(k, _)| k == key).map(|(_, v)| v.as_str()).collect()
    }

    /// Docker's boolean query values: `1`, `true`, `True`.
    pub fn q_bool(&self, key: &str) -> bool {
        self.q(key).is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    }

    /// Like `q_bool`, but `default` when the parameter is absent.
    pub fn q_bool_or(&self, key: &str, default: bool) -> bool {
        match self.q(key) {
            None | Some("") => default,
            Some(_) => self.q_bool(key),
        }
    }

    pub fn keep_alive(&self) -> bool {
        match self.header("connection").map(|v| v.to_ascii_lowercase()) {
            Some(v) if v.contains("close") => false,
            Some(v) if v.contains("keep-alive") => true,
            _ => !self.http10,
        }
    }

    /// The client asked to hijack the connection (`Upgrade: tcp`).
    pub fn wants_upgrade(&self) -> bool {
        self.header("upgrade").is_some()
    }

    fn chunked(&self) -> bool {
        self.header("transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    }

    fn content_length(&self) -> io::Result<u64> {
        match self.header("content-length") {
            None => Ok(0),
            Some(v) => v.trim().parse().map_err(|_| bad("bad content-length")),
        }
    }
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

/// Read one request head. `None` on a clean EOF between requests.
pub async fn read_head<R: AsyncBufRead + Unpin>(r: &mut R) -> io::Result<Option<Head>> {
    let mut lines = Vec::new();
    let mut total = 0;
    loop {
        let mut line = String::new();
        let n = r.read_line(&mut line).await?;
        if n == 0 {
            return if lines.is_empty() && total == 0 { Ok(None) } else { Err(bad("truncated request head")) };
        }
        total += n;
        if total > MAX_HEAD {
            return Err(bad("request head too large"));
        }
        let line = line.trim_end_matches(['\r', '\n']).to_string();
        if line.is_empty() {
            // Tolerate blank lines before the request line (RFC 9112 2.2).
            if lines.is_empty() {
                continue;
            }
            break;
        }
        lines.push(line);
    }
    parse_head(&lines).map(Some)
}

/// Parse the request line and headers.
pub fn parse_head(lines: &[String]) -> io::Result<Head> {
    let first = lines.first().ok_or_else(|| bad("empty request"))?;
    let mut parts = first.split(' ');
    let (method, target, version) = match (parts.next(), parts.next(), parts.next()) {
        (Some(m), Some(t), Some(v)) if v.starts_with("HTTP/") => (m, t, v),
        _ => return Err(bad("bad request line")),
    };
    let mut headers = Vec::new();
    for l in &lines[1..] {
        let (k, v) = l.split_once(':').ok_or_else(|| bad("bad header"))?;
        headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
    }
    let (raw_path, raw_query) = target.split_once('?').unwrap_or((target, ""));
    let query = raw_query
        .split('&')
        .filter(|s| !s.is_empty())
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (percent_decode(k), percent_decode(v))
        })
        .collect();
    Ok(Head {
        method: method.to_ascii_uppercase(),
        path: strip_version(&percent_decode(raw_path)).to_string(),
        query,
        headers,
        http10: version == "HTTP/1.0",
    })
}

/// `/v1.43/containers/json` -> `/containers/json`.
pub fn strip_version(path: &str) -> &str {
    if let Some(rest) = path.strip_prefix("/v") {
        let end = rest.find('/').unwrap_or(rest.len());
        let ver = &rest[..end];
        if !ver.is_empty() && ver.chars().all(|c| c.is_ascii_digit() || c == '.') {
            return if end == rest.len() { "/" } else { &rest[end..] };
        }
    }
    path
}

/// Decode `%XX` escapes and `+` (as space, query style).
pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                let hex = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok());
                match hex {
                    Some(v) => {
                        out.push(v);
                        i += 3;
                        continue;
                    }
                    None => out.push(b'%'),
                }
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Read the whole body into memory, up to `MAX_BODY`.
pub async fn read_body<R: AsyncBufRead + Unpin>(r: &mut R, head: &Head) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    copy_body(r, head, &mut out, MAX_BODY).await?;
    Ok(out)
}

/// Copy the body to `w`, decoding chunked encoding. Fails past `limit` bytes.
pub async fn copy_body<R, W>(r: &mut R, head: &Head, w: &mut W, limit: u64) -> io::Result<u64>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    if !head.chunked() {
        let len = head.content_length()?;
        if len > limit {
            return Err(bad("request body too large"));
        }
        let n = tokio::io::copy(&mut (&mut *r).take(len), w).await?;
        if n != len {
            return Err(bad("truncated request body"));
        }
        return Ok(n);
    }
    let mut total = 0u64;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).await? == 0 {
            return Err(bad("truncated chunked body"));
        }
        let size_str = line.trim().split(';').next().unwrap_or("");
        let size = u64::from_str_radix(size_str, 16).map_err(|_| bad("bad chunk size"))?;
        if size == 0 {
            // Trailers end with an empty line.
            loop {
                let mut t = String::new();
                if r.read_line(&mut t).await? == 0 || t.trim().is_empty() {
                    break;
                }
            }
            break;
        }
        total += size;
        if total > limit {
            return Err(bad("request body too large"));
        }
        let n = tokio::io::copy(&mut (&mut *r).take(size), w).await?;
        if n != size {
            return Err(bad("truncated chunk"));
        }
        let mut crlf = String::new();
        r.read_line(&mut crlf).await?;
    }
    Ok(total)
}

pub fn reason(status: u16) -> &'static str {
    match status {
        101 => "UPGRADED",
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        304 => "Not Modified",
        400 => "Bad Request",
        404 => "Not Found",
        409 => "Conflict",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        _ => "Unknown",
    }
}

/// Headers every Docker daemon response carries.
fn common_headers(out: &mut String) {
    out.push_str(&format!("Api-Version: {API_VERSION}\r\n"));
    out.push_str("Docker-Experimental: false\r\n");
    out.push_str("Ostype: linux\r\n");
    out.push_str(&format!("Server: hullr/{}\r\n", env!("CARGO_PKG_VERSION")));
}

/// A complete response with a fixed body. `head_only` skips the body (HEAD).
pub fn response(status: u16, content_type: &str, extra: &[(&str, &str)], body: &[u8], head_only: bool) -> Vec<u8> {
    let mut h = format!("HTTP/1.1 {status} {}\r\n", reason(status));
    common_headers(&mut h);
    for (k, v) in extra {
        h.push_str(&format!("{k}: {v}\r\n"));
    }
    if status != 204 && status != 304 {
        h.push_str(&format!("Content-Type: {content_type}\r\nContent-Length: {}\r\n", body.len()));
    }
    h.push_str("\r\n");
    let mut out = h.into_bytes();
    if !head_only && status != 204 && status != 304 {
        out.extend_from_slice(body);
    }
    out
}

/// Head of a chunked (streaming) response; follow with `chunk`s and `CHUNK_END`.
pub fn chunked_head(status: u16, content_type: &str) -> Vec<u8> {
    let mut h = format!("HTTP/1.1 {status} {}\r\n", reason(status));
    common_headers(&mut h);
    h.push_str(&format!("Content-Type: {content_type}\r\nTransfer-Encoding: chunked\r\n\r\n"));
    h.into_bytes()
}

/// One chunk of a chunked body (empty data writes nothing).
pub fn chunk(data: &[u8]) -> Vec<u8> {
    if data.is_empty() {
        return Vec::new();
    }
    let mut out = format!("{:x}\r\n", data.len()).into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(b"\r\n");
    out
}

pub const CHUNK_END: &[u8] = b"0\r\n\r\n";

/// Head of a hijacked response. With `upgrade` it is `101 UPGRADED`, as the
/// docker CLI asks for; otherwise a `200` whose body is the raw stream.
pub fn hijack_head(upgrade: bool, content_type: &str) -> Vec<u8> {
    let mut h = if upgrade {
        "HTTP/1.1 101 UPGRADED\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n".to_string()
    } else {
        "HTTP/1.1 200 OK\r\n".to_string()
    };
    common_headers(&mut h);
    h.push_str(&format!("Content-Type: {content_type}\r\n\r\n"));
    h.into_bytes()
}

/// Write bytes and flush.
pub async fn send<W: AsyncWrite + Unpin>(w: &mut W, b: &[u8]) -> io::Result<()> {
    w.write_all(b).await?;
    w.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::BufReader;

    fn lines(s: &str) -> Vec<String> {
        s.split("\r\n").map(String::from).collect()
    }

    #[test]
    fn head_parsing() {
        let h = parse_head(&lines("GET /v1.43/containers/json?all=1&filters=%7B%22a%22%3A1%7D HTTP/1.1\r\nHost: docker\r\nConnection: Upgrade\r\nUpgrade: tcp")).unwrap();
        assert_eq!(h.method, "GET");
        assert_eq!(h.path, "/containers/json");
        assert!(h.q_bool("all"));
        assert_eq!(h.q("filters"), Some(r#"{"a":1}"#));
        assert_eq!(h.header("HOST"), Some("docker"));
        assert!(h.wants_upgrade());
        assert!(parse_head(&lines("garbage")).is_err());
    }

    #[test]
    fn versions() {
        assert_eq!(strip_version("/v1.43/_ping"), "/_ping");
        assert_eq!(strip_version("/_ping"), "/_ping");
        assert_eq!(strip_version("/volumes/v1"), "/volumes/v1");
        assert_eq!(strip_version("/v1.24"), "/");
    }

    #[test]
    fn decode() {
        assert_eq!(percent_decode("a%2Fb+c"), "a/b c");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
    }

    #[test]
    fn keep_alive_rules() {
        let h = parse_head(&lines("GET / HTTP/1.1")).unwrap();
        assert!(h.keep_alive());
        let h = parse_head(&lines("GET / HTTP/1.0")).unwrap();
        assert!(!h.keep_alive());
        let h = parse_head(&lines("GET / HTTP/1.1\r\nConnection: close")).unwrap();
        assert!(!h.keep_alive());
    }

    #[tokio::test]
    async fn bodies() {
        let raw = b"POST /x HTTP/1.1\r\nContent-Length: 5\r\n\r\nhelloPOST /y HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2;ext\r\nde\r\n0\r\n\r\n";
        let mut r = BufReader::new(&raw[..]);
        let h = read_head(&mut r).await.unwrap().unwrap();
        assert_eq!(read_body(&mut r, &h).await.unwrap(), b"hello");
        let h = read_head(&mut r).await.unwrap().unwrap();
        assert_eq!(h.path, "/y");
        assert_eq!(read_body(&mut r, &h).await.unwrap(), b"abcde");
        assert!(read_head(&mut r).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn body_limit() {
        let raw = b"POST /x HTTP/1.1\r\nContent-Length: 10\r\n\r\n0123456789";
        let mut r = BufReader::new(&raw[..]);
        let h = read_head(&mut r).await.unwrap().unwrap();
        let mut sink = Vec::new();
        assert!(copy_body(&mut r, &h, &mut sink, 4).await.is_err());
    }

    #[test]
    fn responses() {
        let r = String::from_utf8(response(200, "text/plain", &[], b"OK", false)).unwrap();
        assert!(r.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(r.contains("Api-Version: 1.43\r\n"));
        assert!(r.ends_with("Content-Length: 2\r\n\r\nOK"));
        let r = String::from_utf8(response(200, "text/plain", &[], b"OK", true)).unwrap();
        assert!(r.ends_with("\r\n\r\n"));
        let r = String::from_utf8(response(204, "x", &[], b"", false)).unwrap();
        assert!(!r.contains("Content-Length"));
        assert_eq!(chunk(b"abc"), b"3\r\nabc\r\n");
        assert!(String::from_utf8(hijack_head(true, "x")).unwrap().starts_with("HTTP/1.1 101 UPGRADED"));
    }
}
