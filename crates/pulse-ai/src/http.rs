//! Minimal HTTP/1.1 client over TcpStream — just enough for the loopback
//! engine APIs. Mirrors the Swift build's posture: short timeouts on
//! polls, a response-size cap, no redirect following (a 3xx is surfaced
//! as a status, never chased).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

pub const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

struct Reader {
    stream: TcpStream,
    buf: Vec<u8>,
    pos: usize,
}

impl Reader {
    fn fill_some(&mut self) -> Result<bool, String> {
        let mut tmp = [0u8; 16384];
        match self.stream.read(&mut tmp) {
            Ok(0) => Ok(false),
            Ok(n) => {
                self.buf.extend_from_slice(&tmp[..n]);
                Ok(true)
            }
            Err(e) => Err(format!("read: {e}")),
        }
    }
    /// Read one CRLF-terminated line (returned without the CRLF).
    fn read_line(&mut self) -> Result<Vec<u8>, String> {
        loop {
            if let Some(idx) = find(&self.buf[self.pos..], b"\r\n") {
                let line = self.buf[self.pos..self.pos + idx].to_vec();
                self.pos += idx + 2;
                return Ok(line);
            }
            if !self.fill_some()? {
                // EOF: return whatever remains
                let rest = self.buf[self.pos..].to_vec();
                self.pos = self.buf.len();
                return Ok(rest);
            }
            if self.buf.len() - self.pos > MAX_RESPONSE_BYTES {
                return Err("response too large".into());
            }
        }
    }
    fn read_exact_n(&mut self, n: usize) -> Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            let avail = self.buf.len() - self.pos;
            if avail > 0 {
                let take = avail.min(n - out.len());
                out.extend_from_slice(&self.buf[self.pos..self.pos + take]);
                self.pos += take;
            } else if !self.fill_some()? {
                break;
            }
        }
        Ok(out)
    }
    fn read_to_eof(&mut self) -> Result<Vec<u8>, String> {
        let mut out = self.buf[self.pos..].to_vec();
        self.pos = self.buf.len();
        loop {
            let mut tmp = [0u8; 16384];
            match self.stream.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => {
                    out.extend_from_slice(&tmp[..n]);
                    if out.len() > MAX_RESPONSE_BYTES {
                        return Err("response too large".into());
                    }
                }
                Err(e) => return Err(format!("read: {e}")),
            }
        }
        Ok(out)
    }
    /// Read one chunk of a chunked body; Ok(None) at the terminal chunk.
    fn read_chunk(&mut self) -> Result<Option<Vec<u8>>, String> {
        let line = self.read_line()?;
        let size_str = String::from_utf8_lossy(&line);
        let size_str = size_str.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|_| format!("bad chunk size: {size_str}"))?;
        if size == 0 {
            // consume trailers up to the blank line
            loop {
                let l = self.read_line()?;
                if l.is_empty() {
                    break;
                }
            }
            return Ok(None);
        }
        let data = self.read_exact_n(size)?;
        let _ = self.read_line()?; // trailing CRLF after chunk data
        Ok(Some(data))
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

struct Head {
    status: u16,
    content_length: Option<usize>,
    chunked: bool,
}

fn read_head(r: &mut Reader) -> Result<Head, String> {
    let status_line = r.read_line()?;
    let status_line = String::from_utf8_lossy(&status_line).into_owned();
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("bad status line: {status_line}"))?;
    let mut head = Head { status, content_length: None, chunked: false };
    loop {
        let line = r.read_line()?;
        if line.is_empty() {
            break;
        }
        let line = String::from_utf8_lossy(&line).into_owned();
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim();
            match name.as_str() {
                "content-length" => head.content_length = value.parse().ok(),
                "transfer-encoding" => {
                    if value.to_ascii_lowercase().contains("chunked") {
                        head.chunked = true;
                    }
                }
                _ => {}
            }
        }
    }
    Ok(head)
}

fn connect(host: &str, port: u16, timeout: Duration) -> Result<TcpStream, String> {
    let addr = format!("{host}:{port}");
    let stream = TcpStream::connect_timeout(
        &addr.parse().map_err(|_| format!("bad address {addr}"))?,
        timeout,
    )
    .map_err(|e| format!("connect {addr}: {e}"))?;
    stream.set_read_timeout(Some(timeout)).ok();
    stream.set_write_timeout(Some(timeout)).ok();
    stream.set_nodelay(true).ok();
    Ok(stream)
}

fn validate_header_token(label: &str, value: &str) -> Result<(), String> {
    if value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
        return Err(format!("invalid {label}: contains control characters"));
    }
    Ok(())
}

fn send(stream: &mut TcpStream, host: &str, port: u16, method: &str, path: &str, body: Option<&[u8]>) -> Result<(), String> {
    validate_header_token("host", host)?;
    validate_header_token("method", method)?;
    validate_header_token("path", path)?;
    if !path.starts_with('/') {
        return Err("invalid path: must start with '/'".into());
    }
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUser-Agent: PulseAI-Rust/1.2\r\nAccept: application/json\r\n"
    );
    if let Some(b) = body {
        req.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", b.len()));
    }
    req.push_str("Connection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).map_err(|e| format!("write: {e}"))?;
    if let Some(b) = body {
        stream.write_all(b).map_err(|e| format!("write body: {e}"))?;
    }
    Ok(())
}

/// One-shot request; the whole body is buffered (with the size cap).
pub fn request(
    host: &str,
    port: u16,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    timeout: Duration,
) -> Result<HttpResponse, String> {
    let mut stream = connect(host, port, timeout)?;
    send(&mut stream, host, port, method, path, body)?;
    let mut r = Reader { stream, buf: Vec::new(), pos: 0 };
    let head = read_head(&mut r)?;
    let body = if head.chunked {
        let mut out = Vec::new();
        while let Some(chunk) = r.read_chunk()? {
            out.extend_from_slice(&chunk);
            if out.len() > MAX_RESPONSE_BYTES {
                return Err("response too large".into());
            }
        }
        out
    } else if let Some(n) = head.content_length {
        if n > MAX_RESPONSE_BYTES {
            return Err("response too large".into());
        }
        r.read_exact_n(n)?
    } else {
        r.read_to_eof()?
    };
    Ok(HttpResponse { status: head.status, body })
}

pub fn get(host: &str, port: u16, path: &str, timeout: Duration) -> Result<HttpResponse, String> {
    request(host, port, "GET", path, None, timeout)
}

/// Streaming POST: invokes `on_line` for each NDJSON line as it arrives,
/// with the arrival instant. Returns the HTTP status.
pub fn post_stream_lines<F: FnMut(&str, Instant)>(
    host: &str,
    port: u16,
    path: &str,
    body: &[u8],
    timeout: Duration,
    mut on_line: F,
) -> Result<u16, String> {
    let mut stream = connect(host, port, timeout)?;
    send(&mut stream, host, port, "POST", path, Some(body))?;
    let mut r = Reader { stream, buf: Vec::new(), pos: 0 };
    let head = read_head(&mut r)?;
    if head.status != 200 {
        return Ok(head.status);
    }
    let mut pending: Vec<u8> = Vec::new();
    let emit = |bytes: &[u8], pending: &mut Vec<u8>, on_line: &mut F| {
        pending.extend_from_slice(bytes);
        while let Some(idx) = pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = pending.drain(..=idx).collect();
            let text = String::from_utf8_lossy(&line).trim().to_string();
            if !text.is_empty() {
                on_line(&text, Instant::now());
            }
        }
    };
    if head.chunked {
        while let Some(chunk) = r.read_chunk()? {
            emit(&chunk, &mut pending, &mut on_line);
        }
    } else if let Some(n) = head.content_length {
        let data = r.read_exact_n(n)?;
        emit(&data, &mut pending, &mut on_line);
    } else {
        let data = r.read_to_eof()?;
        emit(&data, &mut pending, &mut on_line);
    }
    if !pending.is_empty() {
        let text = String::from_utf8_lossy(&pending).trim().to_string();
        if !text.is_empty() {
            on_line(&text, Instant::now());
        }
    }
    Ok(head.status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_crlf_and_nul_header_injection() {
        assert!(validate_header_token("path", "/api/ps").is_ok());
        assert!(validate_header_token("path", "/api/ps\r\nX-Injected: 1").is_err());
        assert!(validate_header_token("host", "127.0.0.1\nEvil").is_err());
        assert!(validate_header_token("method", "GET\0").is_err());
    }
}
